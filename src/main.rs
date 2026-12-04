#![cfg_attr(not(test), windows_subsystem = "windows")]

mod audio;
mod config;
mod domain;
mod net;
mod ui;
mod updater;

use crate::config::loadout_db::LoadoutDatabase;
use crate::config::vehicle_db::{TacticalDatabase, ThreatCategory};
use crate::config::AppConfig;
use crate::domain::match_tracker::EnemyDisplayRow;
use crate::domain::state::{ConnectionState, OverlaySnapshot};
use crate::domain::stats_tracker::PersistedSession;
use crate::domain::tactical_advisor::TacticalSnapshot;
use crate::net::poller::{run_telemetry_worker, WorkerCommand};
use crate::ui::window::{create_and_run_overlay, run_message_loop};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let smoke_test_mode = args.iter().any(|a| a == "--smoke-test");

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let mutex_name: Vec<u16> = "Local\\WTPulseSingleInstanceMutex_v1\0"
        .encode_utf16()
        .collect();
    let instance_mutex = unsafe { CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) };
    if !smoke_test_mode && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return;
    }

    let _ = TacticalDatabase::data_dir();
    let _ = LoadoutDatabase::load();
    let cfg = AppConfig::load();

    let mut initial_snap = OverlaySnapshot::default();
    if smoke_test_mode {
        initial_snap.connection = ConnectionState::InBattle;
        initial_snap.match_stats.kills = 5;
        initial_snap.match_stats.deaths = 1;
        initial_snap.match_stats.assists = 2;
        initial_snap.match_stats.estimated_score = 1325;
        initial_snap.session_stats.matches_played = 8;
        initial_snap.session_stats.matches_won = 6;
        initial_snap.session_stats.matches_lost = 2;
        initial_snap.session_stats.total_kills = 24;
        initial_snap.session_stats.total_deaths = 9;
        initial_snap.session_stats.total_assists = 7;
        initial_snap.enemies = vec![
            EnemyDisplayRow {
                display_name: "VeryLongEnemyPlayerNickname_2026".to_string(),
                vehicle: "Су-25СМ3 (Штурмовик)".to_string(),
                category_rank: ThreatCategory::DangerousCas.sort_rank(),
                category: ThreatCategory::DangerousCas,
                alive: true,
                is_revenge_threat: true,
                is_ally: false,
                is_unconfirmed: false,
            },
            EnemyDisplayRow {
                display_name: "DoomsdayPilot".to_string(),
                vehicle: "☢Su-24M".to_string(),
                category_rank: ThreatCategory::NukeCarrier.sort_rank(),
                category: ThreatCategory::NukeCarrier,
                alive: true,
                is_revenge_threat: false,
                is_ally: false,
                is_unconfirmed: false,
            },
            EnemyDisplayRow {
                display_name: "AntiAirMaster".to_string(),
                vehicle: "Панцирь-С1".to_string(),
                category_rank: ThreatCategory::Spaa.sort_rank(),
                category: ThreatCategory::Spaa,
                alive: true,
                is_revenge_threat: false,
                is_ally: false,
                is_unconfirmed: false,
            },
            EnemyDisplayRow {
                display_name: "SkyRadar".to_string(),
                vehicle: "Leopard 2A7V (PzBtl 123)".to_string(),
                category_rank: ThreatCategory::Ground.sort_rank(),
                category: ThreatCategory::Ground,
                alive: false,
                is_revenge_threat: false,
                is_ally: false,
                is_unconfirmed: false,
            },
        ];
        initial_snap.tactical = TacticalSnapshot {
            sp_balance: Some(610),
            selected_vehicle: "Су-30СМ2".to_string(),
            selected_class: "Истребитель".to_string(),
            in_active_vehicle: false,
            loadout_line: "Набор №5 (тяж. ударный) · Альт.: Набор №1".to_string(),
            price_modifiers_line: "Скидка за разведку (Авиаудар) + Ударные подвесы".to_string(),
            deduction_sp: Some(896),
            outcome_text: "Недостаточно средств: не хватает 286 ОВ".to_string(),
            is_insufficient: true,
            tab_seen: true,
            eliminated_enemies: vec!["EnemyAlpha".into(), "EnemyBravo".into()],
            eliminated_allies: vec!["AllyOne".into()],
            alive_enemies_estimate: Some(4),
            tactical_advice: "Переключитесь на Набор №1 (только УРВВ), чтобы снизить цену вылета."
                .to_string(),
            scout_airstrike_active: true,
            spawn_count: 1,
        };
    } else {
        initial_snap.session_stats = PersistedSession::load_default().stats;
    }

    let shared_snapshot = Arc::new(Mutex::new(initial_snap));
    let (worker_tx, worker_rx) = mpsc::channel::<WorkerCommand>();

    let Ok(hwnd) = create_and_run_overlay(
        cfg.clone(),
        Arc::clone(&shared_snapshot),
        worker_tx.clone(),
        smoke_test_mode,
    ) else {
        return;
    };

    let hwnd_raw = hwnd.0 as isize;
    let snap_for_worker = Arc::clone(&shared_snapshot);

    let worker_handle = if !smoke_test_mode {
        Some(thread::spawn(move || {
            run_telemetry_worker(hwnd_raw, snap_for_worker, worker_rx, cfg);
        }))
    } else {
        None
    };

    run_message_loop();

    let _ = worker_tx.send(WorkerCommand::Shutdown);
    if let Some(h) = worker_handle {
        let _ = h.join();
    }

    if let Ok(handle) = instance_mutex {
        unsafe {
            let _ = CloseHandle(handle);
        }
    }
}
