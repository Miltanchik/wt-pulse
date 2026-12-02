use crate::audio::cues::{SoundCueKind, SoundEngine};
use crate::config::loadout_db::LoadoutDatabase;
use crate::config::vehicle_db::TacticalDatabase;
use crate::config::AppConfig;
use crate::domain::debug_log::UnparsedHudLogger;
use crate::domain::match_state::{ApiProbeResult, MatchStateMachine, MatchTransition};
use crate::domain::match_tracker::MatchTracker;
use crate::domain::parser::{normalize_player_identity, parse_hud_message, CombatEvent};
use crate::domain::state::{ConnectionState, OverlaySnapshot};
use crate::domain::stats_tracker::{current_unix_secs, StatsTracker};
use crate::domain::tactical_advisor::TacticalAdvisor;
use crate::net::client::WtHttpClient;
use crate::net::endpoints::{GameChatItem, HudMsgResponse};
use crate::ui::screen_reader::WtScreenReader;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP_SNAPSHOT_UPDATED: u32 = 0x8001;

const MAX_PENDING_CANDIDATE_EVENTS: usize = 64;
const OCR_SCAN_COOLDOWN_MS: u64 = 750;
const EMPTY_POLLS_BEFORE_RESYNC: u32 = 8;

pub enum WorkerCommand {
    /// Updates runtime config and asynchronously saves `config.json` on the worker thread (zero UI-thread disk I/O)
    UpdateAndSaveConfig(AppConfig),
    UpdateConfigRuntimeOnly(AppConfig),
    ReloadDatabases,
    ResetSession,
    /// Resets ONLY current-match tactical memory (spawns, Tab eliminated list, SP log), keeping permanent loadout DB & session stats
    ResetMatchTactics,
    TestSound(SoundCueKind),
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
    let mut empty_evt_polls: u32 = 0;
    let mut empty_dmg_polls: u32 = 0;
    let mut empty_chat_polls: u32 = 0;
    let mut battle_tick_counter: u32 = 0;
    let mut candidate_map_active = false;
    let mut force_meta_next_tick = false;
    let mut last_poll_at = Instant::now() - Duration::from_secs(5);
    let mut last_spawn_ocr = Instant::now() - Duration::from_secs(5);
    let mut last_tab_ocr = Instant::now() - Duration::from_secs(5);
    let mut pending_candidate_events: Vec<CombatEvent> =
        Vec::with_capacity(MAX_PENDING_CANDIDATE_EVENTS);
    let mut pending_candidate_raw_msgs: Vec<String> =
        Vec::with_capacity(MAX_PENDING_CANDIDATE_EVENTS);
    let mut pending_candidate_chats: Vec<GameChatItem> = Vec::with_capacity(32);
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

        if check_meta {
            let probe = match client.fetch_map_info() {
                Err(()) => {
                    if !state_machine.in_match() {
                        candidate_map_active = false;
                        pending_candidate_events.clear();
                        pending_candidate_raw_msgs.clear();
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
                            sync_hangar_cursors(&mut client, &mut last_evt_id, &mut last_dmg_id);
                            sync_hangar_chat_cursor(&mut client, &mut last_chat_id);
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
                        // and observe `/state` + `/hudmsg` to confirm a real match and exclude Test Drive.
                        let state_valid = if !state_machine.in_match() {
                            if !candidate_map_active {
                                candidate_map_active = true;
                                pending_candidate_events.clear();
                                pending_candidate_raw_msgs.clear();
                                pending_candidate_chats.clear();
                                empty_evt_polls = 0;
                                empty_dmg_polls = 0;
                                empty_chat_polls = 0;
                                calibrate_battle_entry_cursors(
                                    &mut client,
                                    &mut last_evt_id,
                                    &mut last_dmg_id,
                                );
                                calibrate_battle_entry_chat_cursor(&mut client, &mut last_chat_id);
                            }

                            let is_test_drive = mission
                                .as_ref()
                                .map(|m| m.is_explicit_test_drive_or_tutorial())
                                .unwrap_or(false);

                            if !is_test_drive {
                                if let Ok(chats) = poll_gamechat_incremental(
                                    &mut client,
                                    &mut last_chat_id,
                                    &mut empty_chat_polls,
                                ) {
                                    for ch in chats {
                                        if pending_candidate_chats.len() < 32 {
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
                                        &db,
                                        &mut debug_logger,
                                    );
                                    if !parsed.is_empty() {
                                        let my_nick =
                                            normalize_player_identity(&cfg.player_nickname);
                                        state_machine.observe_hud_events(&parsed, &my_nick);
                                        for ev in parsed {
                                            if pending_candidate_events.len()
                                                < MAX_PENDING_CANDIDATE_EVENTS
                                            {
                                                pending_candidate_events.push(ev);
                                            }
                                        }
                                    }
                                }
                            } else {
                                pending_candidate_events.clear();
                                pending_candidate_raw_msgs.clear();
                            }

                            client.fetch_state().map(|s| s.valid).unwrap_or(false)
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
                    tactical_advisor.reset_match_memory();
                    let resumed_cursors =
                        stats_tracker.begin_new_match(match_id, fingerprint, entered_at_unix);

                    // Always replay early `/gamechat` team/squad senders first so IFF is anchored from Kill #1!
                    for ch in pending_candidate_chats.drain(..) {
                        let _ = match_tracker.ingest_gamechat_sender(&ch.sender, &ch.mode, ch.enemy);
                    }

                    if let Some((saved_evt, saved_dmg)) = resumed_cursors {
                        // Resuming the exact same match after an app restart:
                        // advance watermarks past already-persisted IDs so session K/D/A isn't double-counted.
                        if saved_evt > last_evt_id {
                            last_evt_id = saved_evt;
                        }
                        if saved_dmg > last_dmg_id {
                            last_dmg_id = saved_dmg;
                        }
                        pending_candidate_events.clear();
                        pending_candidate_raw_msgs.clear();
                    } else {
                        let my_nick = normalize_player_identity(&cfg.player_nickname);
                        for raw_msg in pending_candidate_raw_msgs.drain(..) {
                            tactical_advisor.observe_hud_text_for_scouting(&raw_msg, &my_nick);
                        }
                        let mut highest_cue: Option<SoundCueKind> = None;
                        for ev in pending_candidate_events.drain(..) {
                            if let Some(cue) = ingest_combat_event_synchronized(
                                &ev,
                                &my_nick,
                                &db,
                                &loadout_db,
                                &cfg,
                                now,
                                &mut match_tracker,
                                &mut stats_tracker,
                                &mut tactical_advisor,
                            ) {
                                highest_cue = merge_cue(highest_cue, cue);
                            }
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
                    empty_evt_polls = 0;
                    empty_dmg_polls = 0;
                    empty_chat_polls = 0;
                    match_tracker.reset_match();
                    tactical_advisor.reset_match_memory();
                    calibrate_battle_entry_cursors(&mut client, &mut last_evt_id, &mut last_dmg_id);
                    calibrate_battle_entry_chat_cursor(&mut client, &mut last_chat_id);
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
                    } else {
                        sync_hangar_cursors(&mut client, &mut last_evt_id, &mut last_dmg_id);
                        sync_hangar_chat_cursor(&mut client, &mut last_chat_id);
                    }
                }
                MatchTransition::None => {}
            }

            // Track local player's active vehicle from `/indicators` and poll `/gamechat` for instant Team IFF
            if state_machine.in_match() {
                if let Ok(chats) = poll_gamechat_incremental(
                    &mut client,
                    &mut last_chat_id,
                    &mut empty_chat_polls,
                ) {
                    let mut chat_cue: Option<SoundCueKind> = None;
                    for ch in &chats {
                        if let Some(cue) =
                            match_tracker.ingest_gamechat_sender(&ch.sender, &ch.mode, ch.enemy)
                        {
                            chat_cue = merge_cue(chat_cue, cue);
                        }
                    }
                    if !chats.is_empty() {
                        sync_disconnected_to_tactical(&mut match_tracker, &mut tactical_advisor);
                    }
                    if let Some(cue) = chat_cue {
                        maybe_fire_cue(&mut sound_engine, &cfg, cue);
                    }
                }
                if let Ok(ind) = client.fetch_indicators() {
                    if ind.valid && !ind.vehicle_type.trim().is_empty() {
                        tactical_advisor.record_player_spawn(
                            &ind.vehicle_type,
                            Some(&ind.army),
                            &db,
                            &loadout_db,
                        );
                    } else if !ind.valid {
                        tactical_advisor.mark_returned_to_spawn_screen();
                        if cfg.enable_screen_ocr
                            && cfg.show_tactical_hud
                            && now.duration_since(last_spawn_ocr)
                                >= Duration::from_millis(OCR_SCAN_COOLDOWN_MS)
                        {
                            last_spawn_ocr = now;
                            if let Some(obs) = screen_reader.scan_spawn_screen() {
                                tactical_advisor
                                    .apply_spawn_screen_observation(obs, &db, &loadout_db);
                            }
                        }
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

        // On-demand Tab scoreboard scan while player holds Tab in War Thunder (syncs BOTH TacticalAdvisor & MatchTracker!)
        if state_machine.in_match()
            && cfg.enable_screen_ocr
            && (cfg.show_tactical_hud || cfg.show_enemy_roster)
            && WtScreenReader::is_tab_held_in_wt()
            && now.duration_since(last_tab_ocr) >= Duration::from_millis(OCR_SCAN_COOLDOWN_MS)
        {
            last_tab_ocr = now;
            if let Some(tab_obs) = screen_reader.scan_tab_scoreboard() {
                match_tracker.sync_tab_roster(
                    &tab_obs.alive_ally_names,
                    &tab_obs.eliminated_allies,
                    &tab_obs.alive_enemy_names,
                    &tab_obs.eliminated_enemies,
                    now,
                );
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
                        &db,
                        &mut debug_logger,
                    );

                    let mut highest_cue: Option<SoundCueKind> = None;
                    for ev in &parsed_events {
                        if let Some(cue) = ingest_combat_event_synchronized(
                            ev,
                            &my_nick,
                            &db,
                            &loadout_db,
                            &cfg,
                            now,
                            &mut match_tracker,
                            &mut stats_tracker,
                            &mut tactical_advisor,
                        ) {
                            highest_cue = merge_cue(highest_cue, cue);
                        }
                    }

                    if !parsed_events.is_empty() {
                        sync_disconnected_to_tactical(&mut match_tracker, &mut tactical_advisor);
                    }
                    if last_evt_id != prev_evt || last_dmg_id != prev_dmg {
                        stats_tracker.update_synced_cursors(last_evt_id, last_dmg_id);
                    }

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
    match_tracker: &mut MatchTracker,
    stats_tracker: &mut StatsTracker,
    tactical_advisor: &mut TacticalAdvisor,
) -> Option<SoundCueKind> {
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

    stats_tracker.ingest_event(ev, db, now);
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

/// Independently monitors `events` and `damage` staleness and safely resyncs ONLY when War Thunder
/// genuinely restarted its non-empty log IDs below our current watermark.
fn maybe_resync_stale_cursors(
    client: &mut WtHttpClient,
    hud: &mut HudMsgResponse,
    last_evt_id: &mut u32,
    last_dmg_id: &mut u32,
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

    if resync_if_server_ids_restarted(client, last_evt_id, last_dmg_id, check_evt, check_dmg) {
        if let Ok(fresh) = client.fetch_hudmsg(*last_evt_id, *last_dmg_id) {
            *hud = fresh;
        }
    }
}

/// Strictly enforces monotonic ID cursors (`id > last_*_id`) and processes items in chronological order
/// (`time`, then `damage` vs `events`, then `id`) so no event is ever double-counted or processed
/// out of order across `events` and `damage`.
fn collect_hud_events(
    hud: &HudMsgResponse,
    last_evt_id: &mut u32,
    last_dmg_id: &mut u32,
    db: &TacticalDatabase,
    debug_logger: &mut UnparsedHudLogger,
) -> Vec<CombatEvent> {
    struct TaggedItem<'a> {
        stream: &'static str,
        time: u32,
        stream_order: u8,
        id: u32,
        enemy: bool,
        msg: &'a str,
    }

    let prev_evt_id = *last_evt_id;
    let prev_dmg_id = *last_dmg_id;
    let mut seen_evt_in_batch: Vec<u32> = Vec::with_capacity(hud.events.len());
    let mut seen_dmg_in_batch: Vec<u32> = Vec::with_capacity(hud.damage.len());

    let mut tagged: Vec<TaggedItem<'_>> =
        Vec::with_capacity(hud.events.len() + hud.damage.len());

    for evt_item in &hud.events {
        if evt_item.id <= prev_evt_id || seen_evt_in_batch.contains(&evt_item.id) {
            continue;
        }
        seen_evt_in_batch.push(evt_item.id);
        if evt_item.id > *last_evt_id {
            *last_evt_id = evt_item.id;
        }
        tagged.push(TaggedItem {
            stream: "events",
            time: evt_item.time.unwrap_or(0),
            stream_order: 0,
            id: evt_item.id,
            enemy: evt_item.enemy,
            msg: &evt_item.msg,
        });
    }

    for dmg_item in &hud.damage {
        if dmg_item.id <= prev_dmg_id || seen_dmg_in_batch.contains(&dmg_item.id) {
            continue;
        }
        seen_dmg_in_batch.push(dmg_item.id);
        if dmg_item.id > *last_dmg_id {
            *last_dmg_id = dmg_item.id;
        }
        tagged.push(TaggedItem {
            stream: "damage",
            time: dmg_item.time.unwrap_or(0),
            stream_order: 1,
            id: dmg_item.id,
            enemy: dmg_item.enemy,
            msg: &dmg_item.msg,
        });
    }

    tagged.sort_by_key(|t| (t.time, t.stream_order, t.id));

    let mut out = Vec::with_capacity(tagged.len());
    for item in tagged {
        if let Some(parsed) = parse_hud_message(item.msg, item.enemy, &db.locale) {
            out.push(parsed);
        } else {
            debug_logger.log_unparsed(item.stream, item.id, item.enemy, item.msg);
        }
    }

    out
}

/// Checks `/hudmsg?lastEvt=0&lastDmg=0` to detect if War Thunder genuinely restarted its log IDs
/// below our current cursor (e.g., delayed ring-buffer clear right after entering a battle).
/// CRITICAL: Never resets a cursor when the returned stream is empty (avoids false reset & replay!).
fn resync_if_server_ids_restarted(
    client: &mut WtHttpClient,
    last_evt: &mut u32,
    last_dmg: &mut u32,
    check_evt: bool,
    check_dmg: bool,
) -> bool {
    let Ok(full) = client.fetch_hudmsg(0, 0) else {
        return false;
    };

    let mut changed = false;
    if check_dmg {
        if let Some(max_dmg) = full.damage.iter().map(|x| x.id).max() {
            if *last_dmg > 0 && max_dmg < *last_dmg {
                *last_dmg = 0;
                changed = true;
            }
        }
    }
    if check_evt {
        if let Some(max_evt) = full.events.iter().map(|x| x.id).max() {
            if *last_evt > 0 && max_evt < *last_evt {
                *last_evt = 0;
                changed = true;
            }
        }
    }
    changed
}

/// Keeps hangar watermark synced to discard post-match leftovers while catching any ID reset to `0`.
fn sync_hangar_cursors(client: &mut WtHttpClient, last_evt: &mut u32, last_dmg: &mut u32) {
    if let Ok(full) = client.fetch_hudmsg(0, 0) {
        let max_evt = full.events.iter().map(|x| x.id).max().unwrap_or(0);
        let max_dmg = full.damage.iter().map(|x| x.id).max().unwrap_or(0);
        *last_evt = max_evt;
        *last_dmg = max_dmg;
    }
}

fn sync_hangar_chat_cursor(client: &mut WtHttpClient, last_chat_id: &mut u32) {
    if let Ok(full) = client.fetch_gamechat(0) {
        *last_chat_id = full.iter().map(|x| x.id).max().unwrap_or(0);
    }
}

fn calibrate_battle_entry_chat_cursor(client: &mut WtHttpClient, last_chat_id: &mut u32) {
    let Ok(full) = client.fetch_gamechat(0) else {
        return;
    };
    let max_id = full.iter().map(|x| x.id).max().unwrap_or(0);
    if max_id < *last_chat_id {
        *last_chat_id = 0;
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
    empty_chat_polls: &mut u32,
) -> Result<Vec<GameChatItem>, ()> {
    let mut items = client.fetch_gamechat(*last_chat_id)?;
    if items.is_empty() {
        *empty_chat_polls = empty_chat_polls.saturating_add(1);
        if *last_chat_id > 0 && *empty_chat_polls >= EMPTY_POLLS_BEFORE_RESYNC {
            *empty_chat_polls = 0;
            if let Ok(full) = client.fetch_gamechat(0) {
                if let Some(max_id) = full.iter().map(|x| x.id).max() {
                    if max_id < *last_chat_id {
                        *last_chat_id = 0;
                        items = full;
                    }
                }
            }
        }
    } else {
        *empty_chat_polls = 0;
    }

    let prev = *last_chat_id;
    let mut fresh = Vec::with_capacity(items.len());
    for item in items {
        if item.id <= prev {
            continue;
        }
        if item.id > *last_chat_id {
            *last_chat_id = item.id;
        }
        fresh.push(item);
    }
    Ok(fresh)
}

/// Calibrates cursors once when a candidate map first loads:
/// - If server IDs reset below our watermark, resets to `0` so all events of the new battle are read.
/// - If server kept an old-match ring buffer with stale high timestamps, advances past stale items.
fn calibrate_battle_entry_cursors(
    client: &mut WtHttpClient,
    last_evt: &mut u32,
    last_dmg: &mut u32,
) {
    let Ok(full) = client.fetch_hudmsg(0, 0) else {
        return;
    };

    let max_dmg = full.damage.iter().map(|x| x.id).max().unwrap_or(0);
    let max_evt = full.events.iter().map(|x| x.id).max().unwrap_or(0);

    if max_dmg < *last_dmg {
        *last_dmg = 0;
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

    if max_evt < *last_evt {
        *last_evt = 0;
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

fn merge_cue(current: Option<SoundCueKind>, next: SoundCueKind) -> Option<SoundCueKind> {
    match (current, next) {
        (Some(SoundCueKind::RevengeThreat), _) | (_, SoundCueKind::RevengeThreat) => {
            Some(SoundCueKind::RevengeThreat)
        }
        (Some(SoundCueKind::CasOrNukeDetected), _) | (_, SoundCueKind::CasOrNukeDetected) => {
            Some(SoundCueKind::CasOrNukeDetected)
        }
        (_, other) => Some(other),
    }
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
            if attacker.canonical_key == my_nick {
                advisor.record_player_spawn(&attacker.vehicle, None, tactical_db, loadout_db);
            }
            if victim.canonical_key == my_nick {
                advisor.record_player_spawn(&victim.vehicle, None, tactical_db, loadout_db);
                advisor.mark_returned_to_spawn_screen();
            }
        }
        CombatEvent::CriticalOrFire { attacker, .. }
        | CombatEvent::PlayerSpottedAlive { actor: attacker, .. } => {
            if attacker.canonical_key == my_nick {
                advisor.record_player_spawn(&attacker.vehicle, None, tactical_db, loadout_db);
            }
        }
        CombatEvent::SelfDeath { victim, .. } => {
            if victim.canonical_key == my_nick {
                advisor.record_player_spawn(&victim.vehicle, None, tactical_db, loadout_db);
                advisor.mark_returned_to_spawn_screen();
            }
        }
        CombatEvent::ZoneCapture {
            actor: Some(actor), ..
        } => {
            if actor.canonical_key == my_nick {
                advisor.record_player_spawn(&actor.vehicle, None, tactical_db, loadout_db);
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
            match_tracker.reclassify_all(db);
        }
        WorkerCommand::ResetSession => {
            stats_tracker.reset_session(in_match);
        }
        WorkerCommand::ResetMatchTactics => {
            let _ = tactical_advisor.reset_match_memory();
        }
        WorkerCommand::TestSound(cue) => {
            sound_engine.trigger(cue, cfg.sound_volume.max(0.25));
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
    let allowed = match cue {
        SoundCueKind::SpaaDetected => cfg.sound_spaa,
        SoundCueKind::CasOrNukeDetected => cfg.sound_cas_nuke,
        SoundCueKind::RevengeThreat => cfg.sound_revenge,
    };
    if allowed {
        engine.trigger(cue, cfg.sound_volume);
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
        let db = TacticalDatabase::load();
        let mut logger = UnparsedHudLogger::new();
        let mut last_evt = 10u32;
        let mut last_dmg = 20u32;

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

        let parsed = collect_hud_events(&hud, &mut last_evt, &mut last_dmg, &db, &mut logger);
        assert_eq!(last_evt, 10);
        assert_eq!(last_dmg, 22);
        assert_eq!(parsed.len(), 2);
        assert!(matches!(parsed[0], CombatEvent::CriticalOrFire { .. }));
        assert!(matches!(parsed[1], CombatEvent::Kill { .. }));
    }
}
