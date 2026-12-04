use crate::audio::cues::{SoundCueKind, SoundEngine};
use crate::config::loadout_db::LoadoutDatabase;
use crate::config::vehicle_db::TacticalDatabase;
use crate::config::{AlertRuleConfig, AppConfig};
use crate::domain::debug_log::UnparsedHudLogger;
use crate::domain::match_state::{ApiProbeResult, MatchStateMachine, MatchTransition};
use crate::domain::match_tracker::MatchTracker;
use crate::domain::parser::{
    is_known_ignored_hud_message, normalize_player_identity, parse_hud_message, CombatEvent,
};
use crate::domain::state::{ConnectionState, OverlaySnapshot};
use crate::domain::stats_tracker::{current_unix_secs, StatsTracker};
use crate::domain::tactical_advisor::TacticalAdvisor;
use crate::net::client::WtHttpClient;
use crate::net::endpoints::{GameChatItem, HudLogItem, HudMsgResponse, IndicatorsResponse};
use crate::ui::screen_reader::WtScreenReader;
use std::collections::HashSet;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP_SNAPSHOT_UPDATED: u32 = 0x8001;

const MAX_PENDING_CANDIDATE_EVENTS: usize = 2048;
const MAX_PENDING_CANDIDATE_CHATS: usize = 256;
const OCR_SCAN_COOLDOWN_MS: u64 = 500;
const EMPTY_POLLS_BEFORE_RESYNC: u32 = 8;

#[derive(Debug, Clone)]
struct ParsedHudEvent {
    is_damage_stream: bool,
    id: u32,
    event: CombatEvent,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StreamAnchor {
    id: u32,
    time: Option<u32>,
    msg_hash: u64,
}

fn fnv1a_hash(s: &str) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

impl StreamAnchor {
    fn from_item(item: &HudLogItem) -> Self {
        Self {
            id: item.id,
            time: item.time,
            msg_hash: fnv1a_hash(&item.msg),
        }
    }

    fn from_chat(item: &GameChatItem) -> Self {
        Self {
            id: item.id,
            time: item.time,
            msg_hash: fnv1a_hash(&item.msg),
        }
    }
}

pub enum WorkerCommand {
    /// Updates runtime config and asynchronously saves `config.json` on the worker thread (zero UI-thread disk I/O)
    UpdateAndSaveConfig(AppConfig),
    UpdateConfigRuntimeOnly(AppConfig),
    ReloadDatabases,
    ResetSession,
    /// Resets ONLY current-match tactical memory (spawns, Tab eliminated list, SP log), keeping permanent loadout DB & session stats
    ResetMatchTactics,
    TestSound(SoundCueKind, AlertRuleConfig),
    Shutdown,
}

pub fn run_telemetry_worker(
    hwnd_raw: isize,
    shared_snapshot: Arc<Mutex<OverlaySnapshot>>,
    cmd_rx: Receiver<WorkerCommand>,
    initial_cfg: AppConfig,
) {
    let mut cfg = initial_cfg;
    let mut db = TacticalDatabase::load();
    let mut loadout_db = LoadoutDatabase::load();
    let sounds_dir = AppConfig::app_data_dir().join("sounds");
    let mut sound_engine = SoundEngine::new(Some(&sounds_dir));
    let mut debug_logger = UnparsedHudLogger::new();

    let mut client = WtHttpClient::new();
    let mut match_tracker = MatchTracker::new(&cfg.player_nickname);
    let mut stats_tracker = StatsTracker::new_persistent(&cfg.player_nickname);
    let mut tactical_advisor = TacticalAdvisor::new();
    let mut screen_reader = WtScreenReader::new();
    let mut state_machine = MatchStateMachine::new();

    let mut last_evt_id: u32 = 0;
    let mut last_dmg_id: u32 = 0;
    let mut last_chat_id: u32 = 0;
    let mut evt_anchor = StreamAnchor::default();
    let mut dmg_anchor = StreamAnchor::default();
    let mut chat_anchor = StreamAnchor::default();
    let mut processed_evt_ids: HashSet<u32> = HashSet::with_capacity(256);
    let mut processed_dmg_ids: HashSet<u32> = HashSet::with_capacity(512);
    let mut empty_evt_polls: u32 = 0;
    let mut empty_dmg_polls: u32 = 0;
    let mut empty_chat_polls: u32 = 0;
    let mut battle_tick_counter: u32 = 0;
    let mut candidate_map_active = false;
    let mut force_meta_next_tick = false;
    let mut last_poll_at = Instant::now() - Duration::from_secs(5);
    let mut last_spawn_ocr = Instant::now() - Duration::from_secs(5);
    let mut last_tab_ocr = Instant::now() - Duration::from_secs(5);
    let mut pending_candidate_events: Vec<ParsedHudEvent> =
        Vec::with_capacity(128);
    let mut pending_candidate_raw_msgs: Vec<String> =
        Vec::with_capacity(128);
    let mut pending_candidate_chats: Vec<GameChatItem> = Vec::with_capacity(64);
    let mut last_published = OverlaySnapshot::default();

    publish_if_changed(
        hwnd_raw,
        &shared_snapshot,
        &mut last_published,
        state_machine.connection_state(),
        &stats_tracker,
        &mut match_tracker,
        &tactical_advisor,
        &loadout_db,
        &cfg,
        true,
    );

    loop {
        // Fast 200ms polling in battle or while confirming map entry; low-power sleep otherwise
        let poll_interval = if state_machine.in_match() || candidate_map_active {
            Duration::from_millis(200)
        } else if state_machine.connection_state() == ConnectionState::InHangar {
            Duration::from_millis(900)
        } else {
            Duration::from_millis(1800)
        };

        let elapsed_since_poll = Instant::now().saturating_duration_since(last_poll_at);
        let wait_timeout = poll_interval.saturating_sub(elapsed_since_poll);

        match cmd_rx.recv_timeout(wait_timeout) {
            Ok(cmd) => {
                let mut should_exit = false;
                let mut save_pending = false;
                handle_worker_cmd(
                    cmd,
                    &mut cfg,
                    &mut db,
                    &mut loadout_db,
                    &mut sound_engine,
                    &mut match_tracker,
                    &mut stats_tracker,
                    &mut tactical_advisor,
                    state_machine.in_match(),
                    &mut should_exit,
                    &mut save_pending,
                );
                while let Ok(extra_cmd) = cmd_rx.try_recv() {
                    handle_worker_cmd(
                        extra_cmd,
                        &mut cfg,
                        &mut db,
                        &mut loadout_db,
                        &mut sound_engine,
                        &mut match_tracker,
                        &mut stats_tracker,
                        &mut tactical_advisor,
                        state_machine.in_match(),
                        &mut should_exit,
                        &mut save_pending,
                    );
                }
                if save_pending {
                    let _ = cfg.save();
                }
                if should_exit {
                    stats_tracker.persist_now();
                    break;
                }
                publish_if_changed(
                    hwnd_raw,
                    &shared_snapshot,
                    &mut last_published,
                    state_machine.connection_state(),
                    &stats_tracker,
                    &mut match_tracker,
                    &tactical_advisor,
                    &loadout_db,
                    &cfg,
                    false,
                );
                // Do NOT starve telemetry polling if enough time has already elapsed!
                if Instant::now().saturating_duration_since(last_poll_at) < poll_interval {
                    continue;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                stats_tracker.persist_now();
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }

        let now = Instant::now();
        last_poll_at = now;
        let now_unix = current_unix_secs();

        // Check 15-second auto-removal of destroyed enemies from visual roster
        // (persistent match death counters remain intact and synced!).
        if state_machine.in_match() {
            let _ = match_tracker.evict_expired_dead(now);
        }

        // Check `/map_info.json` + `/mission.json` + `/indicators` every ~400ms in battle
        // (or immediately after a hudmsg error), and every tick outside confirmed battle.
        let check_meta = !state_machine.in_match()
            || force_meta_next_tick
            || (battle_tick_counter % 2 == 0);
        battle_tick_counter = battle_tick_counter.wrapping_add(1);
        force_meta_next_tick = false;

        let mut already_polled_hud_this_tick = false;
        let was_candidate_map_active = candidate_map_active;
        let mut pre_polled_indicators: Option<IndicatorsResponse> = None;

        if check_meta {
            let probe = match client.fetch_map_info() {
                Err(()) => {
                    if !state_machine.in_match() {
                        candidate_map_active = false;
                        pending_candidate_events.clear();
                        pending_candidate_raw_msgs.clear();
                        pending_candidate_chats.clear();
                    }
                    ApiProbeResult::Unavailable
                }
                Ok(map_info) => {
                    if !map_info.valid {
                        let mission = if state_machine.in_match() {
                            client.fetch_mission().ok()
                        } else {
                            candidate_map_active = false;
                            pending_candidate_events.clear();
                            pending_candidate_raw_msgs.clear();
                            pending_candidate_chats.clear();
                            sync_hangar_cursors(
                                &mut client,
                                &mut last_evt_id,
                                &mut last_dmg_id,
                                &mut evt_anchor,
                                &mut dmg_anchor,
                            );
                            sync_hangar_chat_cursor(
                                &mut client,
                                &mut last_chat_id,
                                &mut chat_anchor,
                            );
                            None
                        };
                        ApiProbeResult::Reachable {
                            map_info,
                            mission,
                            state_valid: false,
                        }
                    } else {
                        let mission = client.fetch_mission().ok();

                        // While waiting to confirm battle entry (`!in_match`), calibrate cursors once
                        // and observe `/indicators` + `/state` + `/hudmsg` to confirm a real match and exclude Test Drive.
                        let state_valid = if !state_machine.in_match() {
                            if !candidate_map_active {
                                candidate_map_active = true;
                                pending_candidate_events.clear();
                                pending_candidate_raw_msgs.clear();
                                pending_candidate_chats.clear();
                                processed_evt_ids.clear();
                                processed_dmg_ids.clear();
                                empty_evt_polls = 0;
                                empty_dmg_polls = 0;
                                empty_chat_polls = 0;
                                // Reset per-match tactical memory ONCE when the new map's Spawn Screen loads,
                                // so pre-spawn SP (`450 ОВ`) & selected vehicle card read before spawning are NOT wiped!
                                tactical_advisor.reset_match_memory();
                                calibrate_battle_entry_cursors(
                                    &mut client,
                                    &mut last_evt_id,
                                    &mut last_dmg_id,
                                    &mut evt_anchor,
                                    &mut dmg_anchor,
                                );
                                calibrate_battle_entry_chat_cursor(
                                    &mut client,
                                    &mut last_chat_id,
                                    &mut chat_anchor,
                                );
                            }

                            let is_test_drive = mission
                                .as_ref()
                                .map(|m| m.is_explicit_test_drive_or_tutorial())
                                .unwrap_or(false);

                            if !is_test_drive {
                                if let Ok(chats) = poll_gamechat_incremental(
                                    &mut client,
                                    &mut last_chat_id,
                                    &mut chat_anchor,
                                    &mut empty_chat_polls,
                                ) {
                                    for ch in chats {
                                        if pending_candidate_chats.len() < MAX_PENDING_CANDIDATE_CHATS {
                                            pending_candidate_chats.push(ch);
                                        }
                                    }
                                }
                                if let Ok(mut hud) = client.fetch_hudmsg(last_evt_id, last_dmg_id) {
                                    already_polled_hud_this_tick = true;
                                    maybe_resync_stale_cursors(
                                        &mut client,
                                        &mut hud,
                                        &mut last_evt_id,
                                        &mut last_dmg_id,
                                        &mut evt_anchor,
                                        &mut dmg_anchor,
                                        &mut processed_evt_ids,
                                        &mut processed_dmg_ids,
                                        &mut empty_evt_polls,
                                        &mut empty_dmg_polls,
                                    );
                                    for item in hud.events.iter().chain(hud.damage.iter()) {
                                        if pending_candidate_raw_msgs.len()
                                            < MAX_PENDING_CANDIDATE_EVENTS
                                        {
                                            pending_candidate_raw_msgs.push(item.msg.clone());
                                        }
                                    }
                                    let parsed = collect_hud_events(
                                        &hud,
                                        &mut last_evt_id,
                                        &mut last_dmg_id,
                                        &mut evt_anchor,
                                        &mut dmg_anchor,
                                        &mut processed_evt_ids,
                                        &mut processed_dmg_ids,
                                        &db,
                                        &mut debug_logger,
                                    );
                                    if !parsed.is_empty() {
                                        let my_nick =
                                            normalize_player_identity(&cfg.player_nickname);
                                        let raw_evs: Vec<CombatEvent> =
                                            parsed.iter().map(|p| p.event.clone()).collect();
                                        state_machine.observe_hud_events(&raw_evs, &my_nick);
                                        for pev in parsed {
                                            if pending_candidate_events.len()
                                                < MAX_PENDING_CANDIDATE_EVENTS
                                            {
                                                pending_candidate_events.push(pev);
                                            }
                                        }
                                    }
                                }
                            } else {
                                pending_candidate_events.clear();
                                pending_candidate_raw_msgs.clear();
                                pending_candidate_chats.clear();
                            }

                            // In Ground RB (`ТРБ`), `/state` is aircraft-only (`valid: false` in tanks!),
                            // whereas `/indicators` turns `valid: true` the instant a tank spawns!
                            let ind_opt = client.fetch_indicators().ok();
                            let ind_valid = ind_opt.as_ref().map(|i| i.valid).unwrap_or(false);
                            pre_polled_indicators = ind_opt;
                            if ind_valid {
                                true
                            } else {
                                client.fetch_state().map(|s| s.valid).unwrap_or(false)
                            }
                        } else {
                            // Already in confirmed match: do not depend on `/state` (respawn/spectator sets valid=false)
                            true
                        };

                        ApiProbeResult::Reachable {
                            map_info,
                            mission,
                            state_valid,
                        }
                    }
                }
            };

            match state_machine.update(probe, now, now_unix) {
                MatchTransition::EnteredMatch {
                    match_id,
                    fingerprint,
                    entered_at_unix,
                } => {
                    empty_evt_polls = 0;
                    empty_dmg_polls = 0;
                    empty_chat_polls = 0;
                    match_tracker.reset_match();
                    if !was_candidate_map_active {
                        tactical_advisor.reset_match_memory();
                    }
                    let resumed_cursors =
                        stats_tracker.begin_new_match(match_id, fingerprint, entered_at_unix);

                    // Always replay early `/gamechat` team/squad senders first so IFF is anchored from Kill #1!
                    for ch in pending_candidate_chats.drain(..) {
                        let _ = match_tracker.ingest_gamechat_sender(&ch.sender, &ch.mode, ch.enemy);
                    }

                    let my_nick = normalize_player_identity(&cfg.player_nickname);
                    for raw_msg in pending_candidate_raw_msgs.drain(..) {
                        tactical_advisor.observe_hud_text_for_scouting(&raw_msg, &my_nick);
                    }

                    if let Some((saved_evt, saved_dmg)) = resumed_cursors {
                        // Resuming the exact same match after an app restart:
                        // 1. Replay ALL candidate events into MatchTracker so Enemy Roster + IFF rebuild cleanly.
                        // 2. Count into StatsTracker STRICTLY for events strictly newer than persisted cursors
                        //    (`id > saved_evt` / `id > saved_dmg`) — zero double-counting AND zero dropped kills!
                        let mut highest_cue: Option<SoundCueKind> = None;
                        for pev in pending_candidate_events.drain(..) {
                            let is_new_for_stats = if pev.is_damage_stream {
                                pev.id > saved_dmg
                            } else {
                                pev.id > saved_evt
                            };
                            let cues = ingest_combat_event_synchronized(
                                &pev.event,
                                &my_nick,
                                &db,
                                &loadout_db,
                                &cfg,
                                now,
                                is_new_for_stats,
                                &mut match_tracker,
                                &mut stats_tracker,
                                &mut tactical_advisor,
                            );
                            if is_new_for_stats {
                                highest_cue = merge_enabled_cues(highest_cue, &cues, &cfg);
                            }
                        }
                        if saved_evt > last_evt_id {
                            last_evt_id = saved_evt;
                        }
                        if saved_dmg > last_dmg_id {
                            last_dmg_id = saved_dmg;
                        }
                        sync_disconnected_to_tactical(&mut match_tracker, &mut tactical_advisor);
                        stats_tracker.update_synced_cursors(last_evt_id, last_dmg_id);
                        stats_tracker.persist_if_dirty();
                        if let Some(cue) = highest_cue {
                            maybe_fire_cue(&mut sound_engine, &cfg, cue);
                        }
                    } else {
                        let mut highest_cue: Option<SoundCueKind> = None;
                        for pev in pending_candidate_events.drain(..) {
                            let cues = ingest_combat_event_synchronized(
                                &pev.event,
                                &my_nick,
                                &db,
                                &loadout_db,
                                &cfg,
                                now,
                                true,
                                &mut match_tracker,
                                &mut stats_tracker,
                                &mut tactical_advisor,
                            );
                            highest_cue = merge_enabled_cues(highest_cue, &cues, &cfg);
                        }
                        sync_disconnected_to_tactical(&mut match_tracker, &mut tactical_advisor);
                        stats_tracker.update_synced_cursors(last_evt_id, last_dmg_id);
                        stats_tracker.persist_now();
                        if let Some(cue) = highest_cue {
                            maybe_fire_cue(&mut sound_engine, &cfg, cue);
                        }
                    }
                }
                MatchTransition::SwitchedMatch {
                    prev_outcome,
                    match_id,
                    fingerprint,
                    entered_at_unix,
                } => {
                    if let Some(out) = prev_outcome {
                        stats_tracker.record_match_outcome(out);
                    }
                    stats_tracker.end_current_match();
                    pending_candidate_events.clear();
                    pending_candidate_raw_msgs.clear();
                    pending_candidate_chats.clear();
                    processed_evt_ids.clear();
                    processed_dmg_ids.clear();
                    empty_evt_polls = 0;
                    empty_dmg_polls = 0;
                    empty_chat_polls = 0;
                    match_tracker.reset_match();
                    tactical_advisor.reset_match_memory();
                    calibrate_battle_entry_cursors(
                        &mut client,
                        &mut last_evt_id,
                        &mut last_dmg_id,
                        &mut evt_anchor,
                        &mut dmg_anchor,
                    );
                    calibrate_battle_entry_chat_cursor(
                        &mut client,
                        &mut last_chat_id,
                        &mut chat_anchor,
                    );
                    let _ = stats_tracker.begin_new_match(match_id, fingerprint, entered_at_unix);
                    stats_tracker.update_synced_cursors(last_evt_id, last_dmg_id);
                    stats_tracker.persist_now();
                }
                MatchTransition::OutcomeRecorded(outcome) => {
                    stats_tracker.record_match_outcome(outcome);
                }
                MatchTransition::ExitedMatch { outcome } => {
                    if let Some(out) = outcome {
                        stats_tracker.record_match_outcome(out);
                    }
                    candidate_map_active = false;
                    pending_candidate_events.clear();
                    pending_candidate_raw_msgs.clear();
                    pending_candidate_chats.clear();
                    processed_evt_ids.clear();
                    processed_dmg_ids.clear();
                    empty_evt_polls = 0;
                    empty_dmg_polls = 0;
                    empty_chat_polls = 0;
                    match_tracker.reset_match();
                    tactical_advisor.reset_match_memory();
                    stats_tracker.end_current_match();
                    if state_machine.connection_state() == ConnectionState::GameOffline {
                        last_evt_id = 0;
                        last_dmg_id = 0;
                        last_chat_id = 0;
                        evt_anchor = StreamAnchor::default();
                        dmg_anchor = StreamAnchor::default();
                        chat_anchor = StreamAnchor::default();
                    } else {
                        sync_hangar_cursors(
                            &mut client,
                            &mut last_evt_id,
                            &mut last_dmg_id,
                            &mut evt_anchor,
                            &mut dmg_anchor,
                        );
                        sync_hangar_chat_cursor(&mut client, &mut last_chat_id, &mut chat_anchor);
                    }
                }
                MatchTransition::None => {}
            }

            // Track local player's active vehicle from `/indicators` and poll `/gamechat` for instant Team IFF
            if state_machine.in_match() {
                if let Ok(chats) = poll_gamechat_incremental(
                    &mut client,
                    &mut last_chat_id,
                    &mut chat_anchor,
                    &mut empty_chat_polls,
                ) {
                    let mut chat_cue: Option<SoundCueKind> = None;
                    for ch in &chats {
                        let cues =
                            match_tracker.ingest_gamechat_sender(&ch.sender, &ch.mode, ch.enemy);
                        chat_cue = merge_enabled_cues(chat_cue, &cues, &cfg);
                    }
                    if !chats.is_empty() {
                        sync_disconnected_to_tactical(&mut match_tracker, &mut tactical_advisor);
                    }
                    if let Some(cue) = chat_cue {
                        maybe_fire_cue(&mut sound_engine, &cfg, cue);
                    }
                }
                let ind_result = match pre_polled_indicators.take() {
                    Some(ind) => Ok(ind),
                    None => client.fetch_indicators(),
                };
                if let Ok(ind) = ind_result {
                    if ind.valid {
                        if !ind.army.trim().is_empty() {
                            match_tracker.observe_local_army(&ind.army);
                        }
                        tactical_advisor.record_player_spawn(
                            &ind.vehicle_type,
                            Some(&ind.army),
                            &db,
                            &loadout_db,
                        );
                    } else {
                        tactical_advisor.on_indicators_invalid();
                    }
                }
                if !tactical_advisor.is_in_active_vehicle()
                    && cfg.enable_screen_ocr
                    && cfg.show_tactical_hud
                    && now.duration_since(last_spawn_ocr)
                        >= Duration::from_millis(OCR_SCAN_COOLDOWN_MS)
                {
                    last_spawn_ocr = now;
                    if let Some(obs) = screen_reader.scan_spawn_screen() {
                        tactical_advisor.apply_spawn_screen_observation(obs, &db, &loadout_db);
                    } else if WtScreenReader::is_wt_foreground_without_tab() {
                        tactical_advisor.notify_spawn_screen_closed_in_battle(&db, &loadout_db);
                    }
                }
            } else if candidate_map_active
                && cfg.enable_screen_ocr
                && cfg.show_tactical_hud
                && now.duration_since(last_spawn_ocr) >= Duration::from_millis(OCR_SCAN_COOLDOWN_MS)
            {
                // Also capture initial pre-spawn screen SP balance & selected vehicle card
                last_spawn_ocr = now;
                if let Some(obs) = screen_reader.scan_spawn_screen() {
                    tactical_advisor.apply_spawn_screen_observation(obs, &db, &loadout_db);
                }
            }
        }

        // On-demand Tab scoreboard scan while player holds Tab in War Thunder (syncs SP balance + TacticalAdvisor + MatchTracker!)
        if state_machine.in_match()
            && cfg.enable_screen_ocr
            && (cfg.show_tactical_hud || cfg.show_enemy_roster)
            && WtScreenReader::is_tab_held_in_wt()
            && now.duration_since(last_tab_ocr) >= Duration::from_millis(OCR_SCAN_COOLDOWN_MS)
        {
            last_tab_ocr = now;
            if let Some(tab_obs) = screen_reader.scan_tab_scoreboard() {
                if !tab_obs.alive_ally_names.is_empty()
                    || !tab_obs.eliminated_allies.is_empty()
                    || !tab_obs.alive_enemy_names.is_empty()
                    || !tab_obs.eliminated_enemies.is_empty()
                {
                    match_tracker.sync_tab_roster(
                        &tab_obs.alive_ally_names,
                        &tab_obs.eliminated_allies,
                        &tab_obs.alive_enemy_names,
                        &tab_obs.eliminated_enemies,
                        now,
                    );
                }
                tactical_advisor.apply_tab_observation(tab_obs);
                sync_disconnected_to_tactical(&mut match_tracker, &mut tactical_advisor);
            }
        }

        if state_machine.in_match() && !already_polled_hud_this_tick {
            match client.fetch_hudmsg(last_evt_id, last_dmg_id) {
                Err(()) => {
                    // Single hudmsg timeout/blip MUST NOT drop match or reset K/D/A!
                    // Prompt the debounced state machine to check `/map_info.json` next tick.
                    force_meta_next_tick = true;
                }
                Ok(mut hud) => {
                    maybe_resync_stale_cursors(
                        &mut client,
                        &mut hud,
                        &mut last_evt_id,
                        &mut last_dmg_id,
                        &mut evt_anchor,
                        &mut dmg_anchor,
                        &mut processed_evt_ids,
                        &mut processed_dmg_ids,
                        &mut empty_evt_polls,
                        &mut empty_dmg_polls,
                    );

                    let my_nick = normalize_player_identity(&cfg.player_nickname);
                    for item in hud.events.iter().chain(hud.damage.iter()) {
                        tactical_advisor.observe_hud_text_for_scouting(&item.msg, &my_nick);
                    }

                    let prev_evt = last_evt_id;
                    let prev_dmg = last_dmg_id;
                    let parsed_events = collect_hud_events(
                        &hud,
                        &mut last_evt_id,
                        &mut last_dmg_id,
                        &mut evt_anchor,
                        &mut dmg_anchor,
                        &mut processed_evt_ids,
                        &mut processed_dmg_ids,
                        &db,
                        &mut debug_logger,
                    );

                    let mut highest_cue: Option<SoundCueKind> = None;
                    // Process EVERY event in the batch without early return (guarantees multi-kills count +N!)
                    for pev in &parsed_events {
                        let cues = ingest_combat_event_synchronized(
                            &pev.event,
                            &my_nick,
                            &db,
                            &loadout_db,
                            &cfg,
                            now,
                            true,
                            &mut match_tracker,
                            &mut stats_tracker,
                            &mut tactical_advisor,
                        );
                        highest_cue = merge_enabled_cues(highest_cue, &cues, &cfg);
                    }

                    if !parsed_events.is_empty() {
                        sync_disconnected_to_tactical(&mut match_tracker, &mut tactical_advisor);
                    }
                    if last_evt_id != prev_evt || last_dmg_id != prev_dmg {
                        stats_tracker.update_synced_cursors(last_evt_id, last_dmg_id);
                    }
                    // Single atomic disk flush AFTER cursors & all kills in the batch are updated!
                    stats_tracker.persist_if_dirty();

                    if let Some(cue) = highest_cue {
                        maybe_fire_cue(&mut sound_engine, &cfg, cue);
                    }
                }
            }
        }

        publish_if_changed(
            hwnd_raw,
            &shared_snapshot,
            &mut last_published,
            state_machine.connection_state(),
            &stats_tracker,
            &mut match_tracker,
            &tactical_advisor,
            &loadout_db,
            &cfg,
            false,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn ingest_combat_event_synchronized(
    ev: &CombatEvent,
    my_nick: &str,
    db: &TacticalDatabase,
    loadout_db: &LoadoutDatabase,
    cfg: &AppConfig,
    now: Instant,
    update_personal_stats: bool,
    match_tracker: &mut MatchTracker,
    stats_tracker: &mut StatsTracker,
    tactical_advisor: &mut TacticalAdvisor,
) -> Vec<SoundCueKind> {
    observe_local_vehicle_from_event(ev, my_nick, tactical_advisor, db, loadout_db);

    // If a player previously flagged as eliminated on Tab performs a live action in HUD,
    // immediately un-eliminate them in TacticalAdvisor!
    match ev {
        CombatEvent::Kill {
            attacker, victim, ..
        } => {
            if attacker.canonical_key != victim.canonical_key {
                tactical_advisor.mark_player_alive(&attacker.canonical_key);
            }
        }
        CombatEvent::CriticalOrFire { attacker, .. }
        | CombatEvent::PlayerSpottedAlive { actor: attacker, .. } => {
            tactical_advisor.mark_player_alive(&attacker.canonical_key);
        }
        CombatEvent::ZoneCapture {
            actor: Some(actor), ..
        } => {
            tactical_advisor.mark_player_alive(&actor.canonical_key);
        }
        _ => {}
    }

    let victim_is_confirmed_ally = match ev {
        CombatEvent::Kill { victim, .. } | CombatEvent::CriticalOrFire { victim, .. } => {
            match_tracker.is_confirmed_friendly(&victim.canonical_key)
        }
        _ => false,
    };

    if update_personal_stats {
        stats_tracker.ingest_event_with_team(ev, db, now, victim_is_confirmed_ally);
    }
    match_tracker.ingest_event(ev, db, now, cfg.revenge_min_secs, cfg.revenge_max_secs)
}

fn sync_disconnected_to_tactical(
    match_tracker: &mut MatchTracker,
    tactical_advisor: &mut TacticalAdvisor,
) {
    let (disc_enemies, disc_allies) = match_tracker.confirmed_disconnected_by_team();
    if !disc_enemies.is_empty() || !disc_allies.is_empty() {
        tactical_advisor.sync_disconnected_players(&disc_enemies, &disc_allies);
    }
}

/// Independently monitors `events` and `damage` staleness and safely resyncs when War Thunder
/// restarted its log IDs (detected via either `max_id < last_id` OR anchor content/time mismatch!).
#[allow(clippy::too_many_arguments)]
fn maybe_resync_stale_cursors(
    client: &mut WtHttpClient,
    hud: &mut HudMsgResponse,
    last_evt_id: &mut u32,
    last_dmg_id: &mut u32,
    evt_anchor: &mut StreamAnchor,
    dmg_anchor: &mut StreamAnchor,
    processed_evt_ids: &mut HashSet<u32>,
    processed_dmg_ids: &mut HashSet<u32>,
    empty_evt_polls: &mut u32,
    empty_dmg_polls: &mut u32,
) {
    if hud.events.is_empty() {
        *empty_evt_polls = empty_evt_polls.saturating_add(1);
    } else {
        *empty_evt_polls = 0;
    }

    if hud.damage.is_empty() {
        *empty_dmg_polls = empty_dmg_polls.saturating_add(1);
    } else {
        *empty_dmg_polls = 0;
    }

    let check_evt = *last_evt_id > 0 && *empty_evt_polls >= EMPTY_POLLS_BEFORE_RESYNC;
    let check_dmg = *last_dmg_id > 0 && *empty_dmg_polls >= EMPTY_POLLS_BEFORE_RESYNC;

    if !check_evt && !check_dmg {
        return;
    }

    if check_evt {
        *empty_evt_polls = 0;
    }
    if check_dmg {
        *empty_dmg_polls = 0;
    }

    if resync_if_server_ids_restarted(
        client,
        last_evt_id,
        last_dmg_id,
        evt_anchor,
        dmg_anchor,
        processed_evt_ids,
        processed_dmg_ids,
        check_evt,
        check_dmg,
    ) {
        if let Ok(fresh) = client.fetch_hudmsg(*last_evt_id, *last_dmg_id) {
            *hud = fresh;
        }
    }
}

/// Strictly deduplicates every event by its unique `id` (NEVER by `time`!), updates
/// `last_evt_id = max(id)` / `last_dmg_id = max(id)` strictly AFTER scanning the ENTIRE array,
/// and sorts chronologically (`time`, `stream`, `id`) so multi-kills in the same second (`time: 120`,
/// `id: 50, 51, 52`) are ALL processed individually!
#[allow(clippy::too_many_arguments)]
fn collect_hud_events(
    hud: &HudMsgResponse,
    last_evt_id: &mut u32,
    last_dmg_id: &mut u32,
    evt_anchor: &mut StreamAnchor,
    dmg_anchor: &mut StreamAnchor,
    processed_evt_ids: &mut HashSet<u32>,
    processed_dmg_ids: &mut HashSet<u32>,
    db: &TacticalDatabase,
    debug_logger: &mut UnparsedHudLogger,
) -> Vec<ParsedHudEvent> {
    struct TaggedItem<'a> {
        stream: &'static str,
        is_damage_stream: bool,
        time: u32,
        stream_order: u8,
        id: u32,
        enemy: bool,
        msg: &'a str,
    }

    let prev_evt_id = *last_evt_id;
    let prev_dmg_id = *last_dmg_id;
    let mut max_evt_id = prev_evt_id;
    let mut max_dmg_id = prev_dmg_id;
    let mut next_evt_anchor = *evt_anchor;
    let mut next_dmg_anchor = *dmg_anchor;

    let mut tagged: Vec<TaggedItem<'_>> =
        Vec::with_capacity(hud.events.len() + hud.damage.len());

    for evt_item in &hud.events {
        if evt_item.id <= prev_evt_id || !processed_evt_ids.insert(evt_item.id) {
            continue;
        }
        if evt_item.id >= max_evt_id {
            max_evt_id = evt_item.id;
            next_evt_anchor = StreamAnchor::from_item(evt_item);
        }
        tagged.push(TaggedItem {
            stream: "events",
            is_damage_stream: false,
            time: evt_item.time.unwrap_or(0),
            stream_order: 0,
            id: evt_item.id,
            enemy: evt_item.enemy,
            msg: &evt_item.msg,
        });
    }

    for dmg_item in &hud.damage {
        if dmg_item.id <= prev_dmg_id || !processed_dmg_ids.insert(dmg_item.id) {
            continue;
        }
        if dmg_item.id >= max_dmg_id {
            max_dmg_id = dmg_item.id;
            next_dmg_anchor = StreamAnchor::from_item(dmg_item);
        }
        tagged.push(TaggedItem {
            stream: "damage",
            is_damage_stream: true,
            time: dmg_item.time.unwrap_or(0),
            stream_order: 1,
            id: dmg_item.id,
            enemy: dmg_item.enemy,
            msg: &dmg_item.msg,
        });
    }

    // Update watermarks strictly AFTER iterating over the entire arrays
    *last_evt_id = max_evt_id;
    *last_dmg_id = max_dmg_id;
    *evt_anchor = next_evt_anchor;
    *dmg_anchor = next_dmg_anchor;

    tagged.sort_by_key(|t| (t.time, t.stream_order, t.id));

    let mut out = Vec::with_capacity(tagged.len());
    for item in tagged {
        if let Some(parsed) = parse_hud_message(item.msg, item.enemy, &db.locale) {
            out.push(ParsedHudEvent {
                is_damage_stream: item.is_damage_stream,
                id: item.id,
                event: parsed,
            });
        } else if !is_known_ignored_hud_message(item.msg) && item.msg.contains('(') {
            // Only log messages containing `(Vehicle)` so pure AI-vs-AI & engine-status lines don't spam disk!
            debug_logger.log_unparsed(item.stream, item.id, item.enemy, item.msg);
        }
    }

    out
}

fn stream_restarted_vs_anchor(items: &[HudLogItem], last_id: u32, anchor: StreamAnchor) -> bool {
    let Some(max_id) = items.iter().map(|x| x.id).max() else {
        return false;
    };
    if last_id > 0 && max_id < last_id {
        return true;
    }
    if anchor.id > 0 && anchor.id == last_id {
        if let Some(at_anchor) = items.iter().find(|x| x.id == anchor.id) {
            if fnv1a_hash(&at_anchor.msg) != anchor.msg_hash {
                return true;
            }
            if let (Some(prev_t), Some(cur_t)) = (anchor.time, at_anchor.time) {
                if cur_t + 5 < prev_t {
                    return true;
                }
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn resync_if_server_ids_restarted(
    client: &mut WtHttpClient,
    last_evt: &mut u32,
    last_dmg: &mut u32,
    evt_anchor: &mut StreamAnchor,
    dmg_anchor: &mut StreamAnchor,
    processed_evt_ids: &mut HashSet<u32>,
    processed_dmg_ids: &mut HashSet<u32>,
    check_evt: bool,
    check_dmg: bool,
) -> bool {
    let Ok(full) = client.fetch_hudmsg(0, 0) else {
        return false;
    };

    let mut changed = false;
    if check_dmg && stream_restarted_vs_anchor(&full.damage, *last_dmg, *dmg_anchor) {
        *last_dmg = 0;
        *dmg_anchor = StreamAnchor::default();
        processed_dmg_ids.clear();
        changed = true;
    }
    if check_evt && stream_restarted_vs_anchor(&full.events, *last_evt, *evt_anchor) {
        *last_evt = 0;
        *evt_anchor = StreamAnchor::default();
        processed_evt_ids.clear();
        changed = true;
    }
    changed
}

/// Keeps hangar watermark synced to discard post-match leftovers while catching any ID reset to `0`.
fn sync_hangar_cursors(
    client: &mut WtHttpClient,
    last_evt: &mut u32,
    last_dmg: &mut u32,
    evt_anchor: &mut StreamAnchor,
    dmg_anchor: &mut StreamAnchor,
) {
    if let Ok(full) = client.fetch_hudmsg(0, 0) {
        if let Some(max_e) = full.events.iter().max_by_key(|x| x.id) {
            *last_evt = max_e.id;
            *evt_anchor = StreamAnchor::from_item(max_e);
        } else {
            *last_evt = 0;
            *evt_anchor = StreamAnchor::default();
        }
        if let Some(max_d) = full.damage.iter().max_by_key(|x| x.id) {
            *last_dmg = max_d.id;
            *dmg_anchor = StreamAnchor::from_item(max_d);
        } else {
            *last_dmg = 0;
            *dmg_anchor = StreamAnchor::default();
        }
    }
}

fn sync_hangar_chat_cursor(
    client: &mut WtHttpClient,
    last_chat_id: &mut u32,
    chat_anchor: &mut StreamAnchor,
) {
    if let Ok(full) = client.fetch_gamechat(0) {
        if let Some(max_c) = full.iter().max_by_key(|x| x.id) {
            *last_chat_id = max_c.id;
            *chat_anchor = StreamAnchor::from_chat(max_c);
        } else {
            *last_chat_id = 0;
            *chat_anchor = StreamAnchor::default();
        }
    }
}

fn chat_restarted_vs_anchor(items: &[GameChatItem], last_id: u32, anchor: StreamAnchor) -> bool {
    let Some(max_id) = items.iter().map(|x| x.id).max() else {
        return false;
    };
    if last_id > 0 && max_id < last_id {
        return true;
    }
    if anchor.id > 0 && anchor.id == last_id {
        if let Some(at_anchor) = items.iter().find(|x| x.id == anchor.id) {
            if fnv1a_hash(&at_anchor.msg) != anchor.msg_hash {
                return true;
            }
            if let (Some(prev_t), Some(cur_t)) = (anchor.time, at_anchor.time) {
                if cur_t + 5 < prev_t {
                    return true;
                }
            }
        }
    }
    false
}

fn calibrate_battle_entry_chat_cursor(
    client: &mut WtHttpClient,
    last_chat_id: &mut u32,
    chat_anchor: &mut StreamAnchor,
) {
    let Ok(full) = client.fetch_gamechat(0) else {
        return;
    };
    if chat_restarted_vs_anchor(&full, *last_chat_id, *chat_anchor) {
        *last_chat_id = 0;
        *chat_anchor = StreamAnchor::default();
    } else if *last_chat_id == 0 {
        let mut stale_watermark = 0u32;
        if let Some(last_time) = full.last().and_then(|x| x.time) {
            for item in &full {
                if let Some(t) = item.time {
                    if t > last_time + 30 {
                        stale_watermark = stale_watermark.max(item.id);
                    }
                }
            }
        }
        *last_chat_id = stale_watermark;
    }
}

fn poll_gamechat_incremental(
    client: &mut WtHttpClient,
    last_chat_id: &mut u32,
    chat_anchor: &mut StreamAnchor,
    empty_chat_polls: &mut u32,
) -> Result<Vec<GameChatItem>, ()> {
    let mut items = client.fetch_gamechat(*last_chat_id)?;
    if items.is_empty() {
        *empty_chat_polls = empty_chat_polls.saturating_add(1);
        if *last_chat_id > 0 && *empty_chat_polls >= EMPTY_POLLS_BEFORE_RESYNC {
            *empty_chat_polls = 0;
            if let Ok(full) = client.fetch_gamechat(0) {
                if chat_restarted_vs_anchor(&full, *last_chat_id, *chat_anchor) {
                    *last_chat_id = 0;
                    *chat_anchor = StreamAnchor::default();
                    items = full;
                }
            }
        }
    } else {
        *empty_chat_polls = 0;
    }

    let prev = *last_chat_id;
    let mut max_id = prev;
    let mut next_anchor = *chat_anchor;
    let mut fresh = Vec::with_capacity(items.len());
    for item in items {
        if item.id <= prev {
            continue;
        }
        if item.id >= max_id {
            max_id = item.id;
            next_anchor = StreamAnchor::from_chat(&item);
        }
        fresh.push(item);
    }
    *last_chat_id = max_id;
    *chat_anchor = next_anchor;
    Ok(fresh)
}

/// Calibrates cursors once when a candidate map first loads:
/// - If server IDs reset OR the item at `last_id` changed (new match started with IDs >= old `last_id`),
///   resets cursor to `0` so NO early kills/deaths of the new battle are ever skipped!
/// - If server kept an old-match ring buffer with stale high timestamps, advances past stale items.
fn calibrate_battle_entry_cursors(
    client: &mut WtHttpClient,
    last_evt: &mut u32,
    last_dmg: &mut u32,
    evt_anchor: &mut StreamAnchor,
    dmg_anchor: &mut StreamAnchor,
) {
    let Ok(full) = client.fetch_hudmsg(0, 0) else {
        return;
    };

    if stream_restarted_vs_anchor(&full.damage, *last_dmg, *dmg_anchor) {
        *last_dmg = 0;
        *dmg_anchor = StreamAnchor::default();
    } else if *last_dmg == 0 {
        let mut stale_watermark = 0u32;
        if let Some(last_time) = full.damage.last().and_then(|x| x.time) {
            for item in &full.damage {
                if let Some(t) = item.time {
                    if t > last_time + 30 {
                        stale_watermark = stale_watermark.max(item.id);
                    }
                }
            }
        }
        *last_dmg = stale_watermark;
    }

    if stream_restarted_vs_anchor(&full.events, *last_evt, *evt_anchor) {
        *last_evt = 0;
        *evt_anchor = StreamAnchor::default();
    } else if *last_evt == 0 {
        let mut stale_evt_watermark = 0u32;
        if let Some(last_time) = full.events.last().and_then(|x| x.time) {
            for item in &full.events {
                if let Some(t) = item.time {
                    if t > last_time + 30 {
                        stale_evt_watermark = stale_evt_watermark.max(item.id);
                    }
                }
            }
        }
        *last_evt = stale_evt_watermark;
    }
}

fn is_cue_audible(cfg: &AppConfig, cue: SoundCueKind) -> bool {
    if !cfg.sound_enabled {
        return false;
    }
    let rule = cfg.alert_rule(cue);
    rule.enabled && rule.sound_enabled
}

/// Filters candidate cues against user alert toggles BEFORE priority merging so a disabled or
/// muted higher-priority alert never swallows an enabled lower-priority alert!
fn merge_enabled_cues(
    mut current: Option<SoundCueKind>,
    candidates: &[SoundCueKind],
    cfg: &AppConfig,
) -> Option<SoundCueKind> {
    for &next in candidates {
        if !is_cue_audible(cfg, next) {
            continue;
        }
        current = match (current, next) {
            (Some(SoundCueKind::RevengeThreat), _) | (_, SoundCueKind::RevengeThreat) => {
                Some(SoundCueKind::RevengeThreat)
            }
            (Some(SoundCueKind::CasOrNukeDetected), _) | (_, SoundCueKind::CasOrNukeDetected) => {
                Some(SoundCueKind::CasOrNukeDetected)
            }
            (_, other) => Some(other),
        };
    }
    current
}

fn observe_local_vehicle_from_event(
    ev: &CombatEvent,
    my_nick: &str,
    advisor: &mut TacticalAdvisor,
    tactical_db: &TacticalDatabase,
    loadout_db: &LoadoutDatabase,
) {
    if my_nick.is_empty() {
        return;
    }
    match ev {
        CombatEvent::Kill {
            attacker, victim, ..
        } => {
            if attacker.canonical_key == my_nick && victim.canonical_key != my_nick {
                advisor.observe_active_hud_vehicle(&attacker.vehicle, tactical_db, loadout_db);
            }
            if victim.canonical_key == my_nick {
                advisor.mark_player_died_in_hud(&victim.vehicle, tactical_db, loadout_db);
            }
        }
        CombatEvent::CriticalOrFire { attacker, .. }
        | CombatEvent::PlayerSpottedAlive { actor: attacker, .. } => {
            if attacker.canonical_key == my_nick {
                advisor.observe_active_hud_vehicle(&attacker.vehicle, tactical_db, loadout_db);
            }
        }
        CombatEvent::SelfDeath { victim, .. } => {
            if victim.canonical_key == my_nick {
                advisor.mark_player_died_in_hud(&victim.vehicle, tactical_db, loadout_db);
            }
        }
        CombatEvent::ZoneCapture {
            actor: Some(actor), ..
        } => {
            if actor.canonical_key == my_nick {
                advisor.observe_active_hud_vehicle(&actor.vehicle, tactical_db, loadout_db);
            }
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_worker_cmd(
    cmd: WorkerCommand,
    cfg: &mut AppConfig,
    db: &mut TacticalDatabase,
    loadout_db: &mut LoadoutDatabase,
    sound_engine: &mut SoundEngine,
    match_tracker: &mut MatchTracker,
    stats_tracker: &mut StatsTracker,
    tactical_advisor: &mut TacticalAdvisor,
    in_match: bool,
    should_exit: &mut bool,
    save_pending: &mut bool,
) {
    match cmd {
        WorkerCommand::UpdateAndSaveConfig(new_cfg) => {
            apply_cfg_update(cfg, new_cfg, match_tracker, stats_tracker);
            *save_pending = true;
        }
        WorkerCommand::UpdateConfigRuntimeOnly(new_cfg) => {
            apply_cfg_update(cfg, new_cfg, match_tracker, stats_tracker);
        }
        WorkerCommand::ReloadDatabases => {
            *db = TacticalDatabase::load();
            *loadout_db = LoadoutDatabase::load();
            let sounds_dir = AppConfig::app_data_dir().join("sounds");
            *sound_engine = SoundEngine::new(Some(&sounds_dir));
            match_tracker.reclassify_all(db);
        }
        WorkerCommand::ResetSession => {
            stats_tracker.reset_session(in_match);
        }
        WorkerCommand::ResetMatchTactics => {
            let _ = tactical_advisor.reset_match_memory();
        }
        WorkerCommand::TestSound(cue, rule) => {
            sound_engine.trigger_rule(cue, &rule.sound_path, rule.volume, true);
        }
        WorkerCommand::Shutdown => {
            *should_exit = true;
        }
    }
}

fn apply_cfg_update(
    cfg: &mut AppConfig,
    new_cfg: AppConfig,
    match_tracker: &mut MatchTracker,
    stats_tracker: &mut StatsTracker,
) {
    let nick_changed = cfg.player_nickname != new_cfg.player_nickname;
    *cfg = new_cfg;
    if nick_changed {
        match_tracker.set_player_nickname(&cfg.player_nickname);
        stats_tracker.set_player_nickname(&cfg.player_nickname);
    }
}

fn maybe_fire_cue(engine: &mut SoundEngine, cfg: &AppConfig, cue: SoundCueKind) {
    if !cfg.sound_enabled {
        return;
    }
    let rule = cfg.alert_rule(cue);
    if rule.enabled && rule.sound_enabled {
        let effective_vol = (rule.volume * cfg.sound_volume).clamp(0.0, 1.0);
        engine.trigger_rule(cue, &rule.sound_path, effective_vol, false);
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_if_changed(
    hwnd_raw: isize,
    shared: &Arc<Mutex<OverlaySnapshot>>,
    last_published: &mut OverlaySnapshot,
    conn: ConnectionState,
    stats: &StatsTracker,
    match_tracker: &mut MatchTracker,
    tactical_advisor: &TacticalAdvisor,
    loadout_db: &LoadoutDatabase,
    cfg: &AppConfig,
    force: bool,
) {
    let candidate = OverlaySnapshot {
        connection: conn,
        match_stats: stats.current,
        session_stats: stats.session,
        enemies: match_tracker.build_enemy_rows(cfg.show_dead_enemies, cfg.show_allies_in_roster),
        roster_counters: match_tracker.build_roster_counters(),
        tactical: tactical_advisor.build_snapshot(loadout_db),
    };

    if !force && candidate == *last_published {
        return;
    }

    *last_published = candidate.clone();
    if let Ok(mut guard) = shared.lock() {
        *guard = candidate;
    }
    if hwnd_raw != 0 {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            let _ = PostMessageW(hwnd, WM_APP_SNAPSHOT_UPDATED, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::endpoints::HudLogItem;

    #[test]
    fn collect_hud_events_enforces_monotonic_ids_and_chronological_order() {
        let db = TacticalDatabase::load_embedded_defaults();
        let mut logger = UnparsedHudLogger::new();
        let mut last_evt = 10u32;
        let mut last_dmg = 20u32;
        let mut evt_anchor = StreamAnchor::default();
        let mut dmg_anchor = StreamAnchor::default();
        let mut seen_evt = HashSet::new();
        let mut seen_dmg = HashSet::new();

        let hud = HudMsgResponse {
            events: vec![
                // Duplicate / old ID <= 10 MUST be ignored!
                HudLogItem {
                    id: 10,
                    msg: "Miltunya (Т-80БВМ) уничтожил EnemyOld (M1A2)".into(),
                    time: Some(50),
                    ..Default::default()
                },
            ],
            damage: vec![
                // Duplicate / old ID <= 20 MUST be ignored!
                HudLogItem {
                    id: 19,
                    msg: "Enemy1 (Leopard 2A7V) уничтожил Miltunya (Т-80БВМ)".into(),
                    time: Some(55),
                    ..Default::default()
                },
                // Valid new ID 22 at t=62 (Kill)
                HudLogItem {
                    id: 22,
                    msg: "Miltunya (Т-80БВМ) уничтожил Enemy2 (Панцирь-С1)".into(),
                    time: Some(62),
                    ..Default::default()
                },
                // Valid new ID 21 at t=60 (Crit before Kill)
                HudLogItem {
                    id: 21,
                    msg: "Miltunya (Т-80БВМ) поджёг Enemy2 (Панцирь-С1)".into(),
                    time: Some(60),
                    ..Default::default()
                },
            ],
        };

        let parsed = collect_hud_events(
            &hud,
            &mut last_evt,
            &mut last_dmg,
            &mut evt_anchor,
            &mut dmg_anchor,
            &mut seen_evt,
            &mut seen_dmg,
            &db,
            &mut logger,
        );
        assert_eq!(last_evt, 10);
        assert_eq!(last_dmg, 22);
        assert_eq!(parsed.len(), 2);
        assert!(matches!(parsed[0].event, CombatEvent::CriticalOrFire { .. }));
        assert!(matches!(parsed[1].event, CombatEvent::Kill { .. }));
    }

    #[test]
    fn multikill_in_same_second_counts_all_unique_ids_in_match_and_session() {
        let db = TacticalDatabase::load_embedded_defaults();
        let mut logger = UnparsedHudLogger::new();
        let mut last_evt = 0u32;
        let mut last_dmg = 49u32;
        let mut evt_anchor = StreamAnchor::default();
        let mut dmg_anchor = StreamAnchor::default();
        let mut seen_evt = HashSet::new();
        let mut seen_dmg = HashSet::new();

        // Exact scenario: bomb/rocket triple-kill at the exact same second (`time: 120`, `id: 50, 51, 52`)
        let hud = HudMsgResponse {
            events: vec![],
            damage: vec![
                HudLogItem {
                    id: 50,
                    msg: "=EREST= Miltunya (Су-25СМ3) уничтожил EnemyOne (M1A2)".into(),
                    time: Some(120),
                    ..Default::default()
                },
                HudLogItem {
                    id: 51,
                    msg: "=EREST= Miltunya (Су-25СМ3) уничтожил EnemyTwo (ADATS)".into(),
                    time: Some(120),
                    ..Default::default()
                },
                HudLogItem {
                    id: 52,
                    msg: "=EREST= Miltunya (Су-25СМ3) уничтожил EnemyThree (Leopard 2A7V)".into(),
                    time: Some(120),
                    ..Default::default()
                },
            ],
        };

        let parsed = collect_hud_events(
            &hud,
            &mut last_evt,
            &mut last_dmg,
            &mut evt_anchor,
            &mut dmg_anchor,
            &mut seen_evt,
            &mut seen_dmg,
            &db,
            &mut logger,
        );
        assert_eq!(last_dmg, 52);
        assert_eq!(parsed.len(), 3);

        let mut stats = StatsTracker::with_storage_path("Miltunya", None);
        let t0 = Instant::now();
        stats.begin_new_match("gen1@100".into(), "gen1:4000x4000:abc".into(), 100);

        for pev in &parsed {
            stats.ingest_event_with_team(&pev.event, &db, t0, false);
        }

        assert_eq!(stats.current.kills, 3, "match kills must equal 3");
        assert_eq!(stats.session.total_kills, 3, "session kills must equal 3");

        // Re-delivering the exact same batch MUST NOT double-count (strict unique ID dedup)
        let replay = collect_hud_events(
            &hud,
            &mut last_evt,
            &mut last_dmg,
            &mut evt_anchor,
            &mut dmg_anchor,
            &mut seen_evt,
            &mut seen_dmg,
            &db,
            &mut logger,
        );
        assert!(replay.is_empty());
        assert_eq!(stats.current.kills, 3);
        assert_eq!(stats.session.total_kills, 3);
    }
}
