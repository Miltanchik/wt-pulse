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
use crate::net::endpoints::HudMsgResponse;
use crate::ui::screen_reader::WtScreenReader;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP_SNAPSHOT_UPDATED: u32 = 0x8001;

const MAX_PENDING_CANDIDATE_EVENTS: usize = 64;
const OCR_SCAN_COOLDOWN_MS: u64 = 900;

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
    let mut empty_battle_polls: u32 = 0;
    let mut battle_tick_counter: u32 = 0;
    let mut candidate_map_active = false;
    let mut force_meta_next_tick = false;
    let mut last_spawn_ocr = Instant::now() - Duration::from_secs(5);
    let mut last_tab_ocr = Instant::now() - Duration::from_secs(5);
    let mut pending_candidate_events: Vec<CombatEvent> =
        Vec::with_capacity(MAX_PENDING_CANDIDATE_EVENTS);
    let mut last_published = OverlaySnapshot::default();

    publish_if_changed(
        hwnd_raw,
        &shared_snapshot,
        &mut last_published,
        state_machine.connection_state(),
        &stats_tracker,
        &match_tracker,
        &tactical_advisor,
        &loadout_db,
        &cfg,
        true,
    );

    loop {
        // Fast 280ms polling in battle or while confirming map entry; low-power sleep otherwise
        let poll_interval = if state_machine.in_match() || candidate_map_active {
            Duration::from_millis(280)
        } else if state_machine.connection_state() == ConnectionState::InHangar {
            Duration::from_millis(1000)
        } else {
            Duration::from_millis(2000)
        };

        match cmd_rx.recv_timeout(poll_interval) {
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
                    &match_tracker,
                    &tactical_advisor,
                    &loadout_db,
                    &cfg,
                    false,
                );
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                stats_tracker.persist_now();
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }

        let now = Instant::now();
        let now_unix = current_unix_secs();

        // Check 15-second auto-removal of destroyed enemies (triggers redraw ONLY on exact expiry tick)
        if state_machine.in_match() {
            let _ = match_tracker.evict_expired_dead(now);
        }

        // Check `/map_info.json` + `/mission.json` every ~840ms in battle (or immediately after a hudmsg error),
        // and every tick outside confirmed battle.
        let check_meta = !state_machine.in_match()
            || force_meta_next_tick
            || (battle_tick_counter % 3 == 0);
        battle_tick_counter = battle_tick_counter.wrapping_add(1);
        force_meta_next_tick = false;

        let mut already_polled_hud_this_tick = false;

        if check_meta {
            let probe = match client.fetch_map_info() {
                Err(()) => {
                    if !state_machine.in_match() {
                        candidate_map_active = false;
                        pending_candidate_events.clear();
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
                            sync_hangar_cursors(&mut client, &mut last_evt_id, &mut last_dmg_id);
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
                                calibrate_battle_entry_cursors(
                                    &mut client,
                                    &mut last_evt_id,
                                    &mut last_dmg_id,
                                );
                            }

                            let is_test_drive = mission
                                .as_ref()
                                .map(|m| m.is_explicit_test_drive_or_tutorial())
                                .unwrap_or(false);

                            if !is_test_drive {
                                if let Ok(hud) = client.fetch_hudmsg(last_evt_id, last_dmg_id) {
                                    already_polled_hud_this_tick = true;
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
                    empty_battle_polls = 0;
                    match_tracker.reset_match();
                    tactical_advisor.reset_match_memory();
                    stats_tracker.begin_new_match(match_id, fingerprint, entered_at_unix);

                    // Replay any early-battle events buffered during candidate confirmation
                    let my_nick = normalize_player_identity(&cfg.player_nickname);
                    let mut highest_cue: Option<SoundCueKind> = None;
                    for ev in pending_candidate_events.drain(..) {
                        observe_local_vehicle_from_event(
                            &ev,
                            &my_nick,
                            &mut tactical_advisor,
                            &db,
                            &loadout_db,
                        );
                        stats_tracker.ingest_event(&ev, &db, now);
                        if let Some(cue) = match_tracker.ingest_event(
                            &ev,
                            &db,
                            now,
                            cfg.revenge_min_secs,
                            cfg.revenge_max_secs,
                        ) {
                            highest_cue = merge_cue(highest_cue, cue);
                        }
                    }
                    if let Some(cue) = highest_cue {
                        maybe_fire_cue(&mut sound_engine, &cfg, cue);
                    }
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
                    empty_battle_polls = 0;
                    match_tracker.reset_match();
                    tactical_advisor.reset_match_memory();
                    stats_tracker.end_current_match();
                    if state_machine.connection_state() == ConnectionState::GameOffline {
                        last_evt_id = 0;
                        last_dmg_id = 0;
                    } else {
                        sync_hangar_cursors(&mut client, &mut last_evt_id, &mut last_dmg_id);
                    }
                }
                MatchTransition::None => {}
            }

            // Track local player's active vehicle from `/indicators` and scan spawn screen when not spawned
            if state_machine.in_match() {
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

        // On-demand Tab scoreboard scan ONLY while player holds Tab in War Thunder (zero combat overhead)
        if state_machine.in_match()
            && cfg.enable_screen_ocr
            && cfg.show_tactical_hud
            && WtScreenReader::is_tab_held_in_wt()
            && now.duration_since(last_tab_ocr) >= Duration::from_millis(OCR_SCAN_COOLDOWN_MS)
        {
            last_tab_ocr = now;
            if let Some(tab_obs) = screen_reader.scan_tab_scoreboard() {
                tactical_advisor.apply_tab_observation(tab_obs);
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
                    // Unstick cursors ONLY if WT genuinely reset its server-side log IDs below our watermark.
                    // CRITICAL: Never reset match stats or increment `matches_played` here!
                    if hud.damage.is_empty() && hud.events.is_empty() {
                        empty_battle_polls = empty_battle_polls.saturating_add(1);
                        if empty_battle_polls >= 6 && (last_dmg_id > 0 || last_evt_id > 0) {
                            empty_battle_polls = 0;
                            if resync_if_server_ids_restarted(
                                &mut client,
                                &mut last_evt_id,
                                &mut last_dmg_id,
                            ) {
                                if let Ok(fresh) = client.fetch_hudmsg(last_evt_id, last_dmg_id) {
                                    hud = fresh;
                                }
                            }
                        }
                    } else {
                        empty_battle_polls = 0;
                    }

                    let my_nick = normalize_player_identity(&cfg.player_nickname);
                    for item in hud.events.iter().chain(hud.damage.iter()) {
                        tactical_advisor.observe_hud_text_for_scouting(&item.msg, &my_nick);
                    }

                    let parsed_events = collect_hud_events(
                        &hud,
                        &mut last_evt_id,
                        &mut last_dmg_id,
                        &db,
                        &mut debug_logger,
                    );

                    let mut highest_cue: Option<SoundCueKind> = None;
                    for ev in &parsed_events {
                        observe_local_vehicle_from_event(
                            ev,
                            &my_nick,
                            &mut tactical_advisor,
                            &db,
                            &loadout_db,
                        );
                        stats_tracker.ingest_event(ev, &db, now);
                        if let Some(cue) = match_tracker.ingest_event(
                            ev,
                            &db,
                            now,
                            cfg.revenge_min_secs,
                            cfg.revenge_max_secs,
                        ) {
                            highest_cue = merge_cue(highest_cue, cue);
                        }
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
            &match_tracker,
            &tactical_advisor,
            &loadout_db,
            &cfg,
            false,
        );
    }
}

fn collect_hud_events(
    hud: &HudMsgResponse,
    last_evt_id: &mut u32,
    last_dmg_id: &mut u32,
    db: &TacticalDatabase,
    debug_logger: &mut UnparsedHudLogger,
) -> Vec<CombatEvent> {
    let mut out = Vec::with_capacity(hud.events.len() + hud.damage.len());

    for evt_item in &hud.events {
        if evt_item.id > *last_evt_id {
            *last_evt_id = evt_item.id;
        }
        if let Some(parsed) = parse_hud_message(&evt_item.msg, evt_item.enemy, &db.locale) {
            out.push(parsed);
        } else {
            debug_logger.log_unparsed("events", evt_item.id, evt_item.enemy, &evt_item.msg);
        }
    }

    for dmg_item in &hud.damage {
        if dmg_item.id > *last_dmg_id {
            *last_dmg_id = dmg_item.id;
        }
        if let Some(parsed) = parse_hud_message(&dmg_item.msg, dmg_item.enemy, &db.locale) {
            out.push(parsed);
        } else {
            debug_logger.log_unparsed("damage", dmg_item.id, dmg_item.enemy, &dmg_item.msg);
        }
    }

    out
}

/// Checks `/hudmsg?lastEvt=0&lastDmg=0` to detect if War Thunder genuinely restarted its log IDs
/// below our current cursor (e.g., delayed ring-buffer clear right after entering a battle).
/// Only resets the cursor — NEVER resets match stats or increments match count!
fn resync_if_server_ids_restarted(
    client: &mut WtHttpClient,
    last_evt: &mut u32,
    last_dmg: &mut u32,
) -> bool {
    let Ok(full) = client.fetch_hudmsg(0, 0) else {
        return false;
    };
    let max_evt = full.events.last().map(|x| x.id).unwrap_or(0);
    let max_dmg = full.damage.last().map(|x| x.id).unwrap_or(0);

    let mut changed = false;
    if *last_dmg > 0 && max_dmg < *last_dmg {
        *last_dmg = 0;
        changed = true;
    }
    if *last_evt > 0 && max_evt < *last_evt {
        *last_evt = 0;
        changed = true;
    }
    changed
}

/// Keeps hangar watermark synced to discard post-match leftovers while catching any ID reset to `0`.
fn sync_hangar_cursors(client: &mut WtHttpClient, last_evt: &mut u32, last_dmg: &mut u32) {
    if let Ok(full) = client.fetch_hudmsg(0, 0) {
        let max_evt = full.events.last().map(|x| x.id).unwrap_or(0);
        let max_dmg = full.damage.last().map(|x| x.id).unwrap_or(0);
        *last_evt = max_evt;
        *last_dmg = max_dmg;
    }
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

    let max_dmg = full.damage.last().map(|x| x.id).unwrap_or(0);
    let max_evt = full.events.last().map(|x| x.id).unwrap_or(0);

    if max_dmg < *last_dmg {
        *last_dmg = 0;
    } else if *last_dmg == 0 {
        let mut stale_watermark = 0u32;
        if let Some(last_time) = full.damage.last().and_then(|x| x.time) {
            for item in &full.damage {
                if let Some(t) = item.time {
                    if t > last_time + 30 {
                        stale_watermark = item.id;
                    }
                }
            }
        }
        *last_dmg = stale_watermark;
    }

    if max_evt < *last_evt {
        *last_evt = 0;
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
            } else if victim.canonical_key == my_nick {
                advisor.record_player_spawn(&victim.vehicle, None, tactical_db, loadout_db);
                advisor.mark_returned_to_spawn_screen();
            }
        }
        CombatEvent::CriticalOrFire { attacker, .. } => {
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
    match_tracker: &MatchTracker,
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
