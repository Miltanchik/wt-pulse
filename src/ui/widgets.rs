use crate::audio::cues::{sound_display_name, SoundCueKind};
use crate::config::vehicle_db::ThreatCategory;
use crate::config::{AlertRuleConfig, AppConfig, ALERT_COLOR_PALETTE};
use crate::domain::state::{ConnectionState, OverlaySnapshot};
use crate::ui::d2d_context::{rgba, D2DRenderer};
use crate::updater::{UpdateCheckState, UpdateSnapshot};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetId {
    KdaHud,
    SessionStats,
    EnemyRoster,
    TacticalHud,
    SettingsPanel,
    FirstRunModal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractiveControl {
    FirstRunSaveBtn,
    LockOverlayBtn,
    ResetSessionBtn,
    ResetMatchTacticsBtn,
    NicknameInputBox,
    OpacitySlider,
    ScaleSlider,
    VolumeSlider,
    ToggleEnemyRoster,
    ToggleDeadEnemies,
    ToggleShowAllies,
    ToggleKdaHud,
    ToggleSessionStats,
    ToggleTacticalHud,
    ToggleScreenOcr,
    ToggleAutoHideHangar,
    ToggleSoundMaster,
    ToggleAlertEnabled(SoundCueKind),
    ToggleAlertSound(SoundCueKind),
    ExpandAlertSettings(SoundCueKind),
    AlertVolumeSlider(SoundCueKind),
    AlertPickSoundFile(SoundCueKind),
    AlertCycleBuiltinSound(SoundCueKind),
    AlertResetSound(SoundCueKind),
    AlertPickColor(SoundCueKind, [u8; 3]),
    TestSound(SoundCueKind),
    RebindVisibleHotkey,
    RebindLockHotkey,
    ReloadJsonBtn,
    OpenDataFolderBtn,
    CheckUpdatesBtn,
    InstallUpdateBtn,
    ExitAppBtn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyCaptureTarget {
    None,
    ToggleVisible,
    ToggleLock,
}

#[derive(Debug, Clone, Default)]
pub struct FrameHitMap {
    pub widget_bounds: Vec<(WidgetId, D2D_RECT_F)>,
    pub controls: Vec<(InteractiveControl, D2D_RECT_F)>,
}

impl FrameHitMap {
    pub fn clear(&mut self) {
        self.widget_bounds.clear();
        self.controls.clear();
    }

    pub fn hit_control(&self, x: f32, y: f32) -> Option<(InteractiveControl, D2D_RECT_F)> {
        for &(ctrl, rect) in self.controls.iter().rev() {
            if point_in_rect(x, y, rect) {
                return Some((ctrl, rect));
            }
        }
        None
    }

    pub fn hit_widget(&self, x: f32, y: f32) -> Option<(WidgetId, D2D_RECT_F)> {
        for &(id, rect) in self.widget_bounds.iter().rev() {
            if point_in_rect(x, y, rect) {
                return Some((id, rect));
            }
        }
        None
    }
}

pub fn point_in_rect(x: f32, y: f32, r: D2D_RECT_F) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

pub struct UiRenderParams<'a> {
    pub cfg: &'a AppConfig,
    pub snap: &'a OverlaySnapshot,
    pub updater: &'a UpdateSnapshot,
    pub unlocked: bool,
    pub first_run_modal: bool,
    pub nickname_focused: bool,
    pub hk_capture: HotkeyCaptureTarget,
    pub expanded_alert: Option<SoundCueKind>,
    pub roster_scroll_offset: usize,
    pub status_toast: Option<&'a str>,
}

pub fn render_overlay_scene(
    r: &mut D2DRenderer,
    p: &UiRenderParams<'_>,
    hits: &mut FrameHitMap,
) {
    hits.clear();
    let s = p.cfg.ui_scale;
    r.ensure_scale(s);

    let sw = r.width as f32;
    let sh = r.height as f32;

    // Dedicated compact First-Run Nickname Modal on initial startup
    if p.first_run_modal {
        draw_first_run_nickname_modal(r, p, sw, sh, s, hits);
        return;
    }

    let bg_alpha = p.cfg.opacity;
    let hide_in_hangar = !p.unlocked
        && p.cfg.auto_hide_in_hangar
        && p.snap.connection != ConnectionState::InBattle;

    if p.cfg.show_kda_hud && !hide_in_hangar {
        draw_kda_widget(r, p, sw, sh, s, bg_alpha, hits);
    }

    if p.cfg.show_session_stats && !hide_in_hangar {
        draw_session_widget(r, p, sw, sh, s, bg_alpha, hits);
    }

    if p.cfg.show_enemy_roster && !hide_in_hangar {
        draw_enemy_roster_widget(r, p, sw, sh, s, bg_alpha, hits);
    }

    if p.cfg.show_tactical_hud && !hide_in_hangar {
        draw_tactical_widget(r, p, sw, sh, s, bg_alpha, hits);
    }

    if p.unlocked {
        draw_settings_panel(r, p, sw, sh, s, hits);
    }
}

/// Draws optional subtle background ONLY if user raised `opacity > 0` or is dragging widgets in `Unlock` mode.
/// By default (`opacity == 0.0` in Locked mode), draws NOTHING — 100% pure transparent HUD!
fn draw_widget_backdrop(
    r: &D2DRenderer,
    box_rect: D2D_RECT_F,
    bg_alpha: f32,
    unlocked: bool,
) {
    if bg_alpha > 0.01 {
        r.fill_round_rect(box_rect, 5.0, rgba(10, 14, 20, bg_alpha));
    } else if unlocked {
        r.fill_round_rect(box_rect, 5.0, rgba(14, 20, 30, 0.38));
    }

    if unlocked {
        r.stroke_round_rect(box_rect, 5.0, 1.2, rgba(76, 166, 255, 0.65));
    }
}

fn draw_first_run_nickname_modal(
    r: &D2DRenderer,
    p: &UiRenderParams<'_>,
    sw: f32,
    sh: f32,
    s: f32,
    hits: &mut FrameHitMap,
) {
    let w = (430.0 * s).min(sw - 24.0);
    let h = (196.0 * s).min(sh - 24.0);
    let x = ((sw - w) * 0.5).max(12.0);
    let y = ((sh - h) * 0.42).max(12.0);
    let modal = rect(x, y, w, h);

    r.fill_round_rect(modal, 8.0, rgba(15, 19, 28, 0.96));
    r.stroke_round_rect(modal, 8.0, 1.5, rgba(76, 166, 255, 0.80));
    hits.widget_bounds.push((WidgetId::FirstRunModal, modal));

    let pad = 16.0 * s;
    let mut cy = y + 14.0 * s;

    r.draw_text_shadowed(
        "WT PULSE · ВВЕДИТЕ ВАШ НИКНЕЙМ WAR THUNDER",
        &r.styles.header,
        rect(x + pad, cy, w - 2.0 * pad, 20.0 * s),
        rgba(242, 247, 255, 1.0),
        0,
    );
    cy += 24.0 * s;

    r.draw_text_shadowed(
        "Никнейм нужен для точного подсчета личного K/D/A, разделения «Свой / Чужой» и работы трекера мстителей (полковой тег вводить не нужно).",
        &r.styles.body_wrap,
        rect(x + pad, cy, w - 2.0 * pad, 42.0 * s),
        rgba(178, 190, 208, 0.96),
        0,
    );
    cy += 48.0 * s;

    let input_box = rect(x + pad, cy, w - 2.0 * pad, 30.0 * s);
    r.fill_round_rect(input_box, 5.0, rgba(8, 11, 16, 0.95));
    r.stroke_round_rect(
        input_box,
        5.0,
        1.5,
        if p.nickname_focused {
            rgba(76, 166, 255, 0.95)
        } else {
            rgba(255, 255, 255, 0.25)
        },
    );

    let display_txt = if p.cfg.player_nickname.is_empty() && !p.nickname_focused {
        "Ваш никнейм (поддерживается Ctrl+V)...".to_string()
    } else if p.nickname_focused {
        format!("{}|", p.cfg.player_nickname)
    } else {
        p.cfg.player_nickname.clone()
    };

    r.draw_text_shadowed(
        &display_txt,
        &r.styles.row_main,
        rect(
            input_box.left + 10.0 * s,
            input_box.top,
            (input_box.right - input_box.left) - 20.0 * s,
            30.0 * s,
        ),
        if p.cfg.player_nickname.is_empty() && !p.nickname_focused {
            rgba(130, 142, 160, 0.85)
        } else {
            rgba(248, 250, 252, 1.0)
        },
        0,
    );
    hits.controls
        .push((InteractiveControl::NicknameInputBox, input_box));
    cy += 40.0 * s;

    let save_btn = rect(x + pad, cy, w - 2.0 * pad, 30.0 * s);
    let can_save = !p.cfg.player_nickname.trim().is_empty();
    r.fill_round_rect(
        save_btn,
        5.0,
        if can_save {
            rgba(48, 209, 88, 0.28)
        } else {
            rgba(255, 255, 255, 0.07)
        },
    );
    r.stroke_round_rect(
        save_btn,
        5.0,
        1.2,
        if can_save {
            rgba(48, 209, 88, 0.90)
        } else {
            rgba(255, 255, 255, 0.18)
        },
    );
    r.draw_text_shadowed(
        "СОХРАНИТЬ И ЗАПУСТИТЬ ОВЕРЛЕЙ (ENTER)",
        &r.styles.badge,
        save_btn,
        if can_save {
            rgba(115, 248, 145, 1.0)
        } else {
            rgba(155, 165, 180, 0.85)
        },
        2,
    );
    hits.controls
        .push((InteractiveControl::FirstRunSaveBtn, save_btn));
}

fn draw_kda_widget(
    r: &D2DRenderer,
    p: &UiRenderParams<'_>,
    sw: f32,
    sh: f32,
    s: f32,
    bg_alpha: f32,
    hits: &mut FrameHitMap,
) {
    let w = 286.0 * s;
    let h = 52.0 * s;
    let x = (p.cfg.pos_kda_hud.0 * sw).clamp(2.0, (sw - w - 2.0).max(2.0));
    let y = (p.cfg.pos_kda_hud.1 * sh).clamp(2.0, (sh - h - 2.0).max(2.0));
    let card = rect(x, y, w, h);

    draw_widget_backdrop(r, card, bg_alpha, p.unlocked);
    hits.widget_bounds.push((WidgetId::KdaHud, card));

    let dot_col = match p.snap.connection {
        ConnectionState::InBattle => rgba(50, 215, 75, 1.0),
        ConnectionState::InHangar => rgba(255, 159, 10, 1.0),
        ConnectionState::GameOffline => rgba(152, 160, 174, 0.90),
    };
    let dot_r = 3.0 * s;
    r.fill_round_rect(
        rect(x + 4.0 * s, y + 5.0 * s, dot_r * 2.0, dot_r * 2.0),
        dot_r,
        dot_col,
    );

    let title_text = if p.cfg.player_nickname.is_empty() {
        format!(
            "{} · НИК НЕ ЗАДАН ({})",
            p.snap.connection.status_badge(),
            p.cfg.hotkey_toggle_lock.format_label()
        )
    } else {
        format!(
            "{} · {}",
            p.snap.connection.status_badge(),
            p.cfg.player_nickname
        )
    };
    r.draw_text_shadowed(
        &title_text,
        &r.styles.metric_lbl,
        rect(x + 13.0 * s, y + 1.0 * s, w - 16.0 * s, 14.0 * s),
        rgba(202, 212, 226, 0.95),
        0,
    );

    let ms = &p.snap.match_stats;
    let cols = [
        ("K", format!("{}", ms.kills), rgba(248, 250, 252, 1.0)),
        ("D", format!("{}", ms.deaths), rgba(255, 105, 97, 1.0)),
        ("A", format!("{}", ms.assists), rgba(100, 210, 255, 1.0)),
        ("K/D", format!("{:.2}", ms.kd_ratio()), rgba(50, 215, 75, 1.0)),
        ("~ОЧКИ", format!("{}", ms.estimated_score), rgba(255, 214, 10, 1.0)),
    ];

    let col_w = (w - 6.0 * s) / (cols.len() as f32);
    for (i, (lbl, val, col)) in cols.iter().enumerate() {
        let cx = x + 3.0 * s + (i as f32) * col_w;
        r.draw_text_shadowed(
            val,
            &r.styles.metric_val,
            rect(cx, y + 15.0 * s, col_w, 20.0 * s),
            *col,
            2,
        );
        r.draw_text_shadowed(
            lbl,
            &r.styles.metric_lbl,
            rect(cx, y + 35.0 * s, col_w, 14.0 * s),
            rgba(182, 192, 208, 0.94),
            2,
        );
    }
}

fn draw_session_widget(
    r: &D2DRenderer,
    p: &UiRenderParams<'_>,
    sw: f32,
    sh: f32,
    s: f32,
    bg_alpha: f32,
    hits: &mut FrameHitMap,
) {
    let w = 316.0 * s;
    let h = 52.0 * s;
    let x = (p.cfg.pos_session_stats.0 * sw).clamp(2.0, (sw - w - 2.0).max(2.0));
    let y = (p.cfg.pos_session_stats.1 * sh).clamp(2.0, (sh - h - 2.0).max(2.0));
    let card = rect(x, y, w, h);

    draw_widget_backdrop(r, card, bg_alpha, p.unlocked);
    hits.widget_bounds.push((WidgetId::SessionStats, card));

    r.draw_text_shadowed(
        "СЕССИЯ",
        &r.styles.metric_lbl,
        rect(x + 6.0 * s, y + 2.0 * s, 110.0 * s, 14.0 * s),
        rgba(202, 212, 226, 0.95),
        0,
    );

    if p.unlocked {
        let btn = rect(x + w - 102.0 * s, y + 1.5 * s, 96.0 * s, 15.0 * s);
        r.fill_round_rect(btn, 3.5, rgba(255, 69, 58, 0.28));
        r.stroke_round_rect(btn, 3.5, 1.0, rgba(255, 69, 58, 0.78));
        r.draw_text_shadowed(
            "СБРОС СЕССИИ",
            &r.styles.badge_sm,
            btn,
            rgba(255, 148, 138, 1.0),
            2,
        );
        hits.controls
            .push((InteractiveControl::ResetSessionBtn, btn));
    }

    let ss = &p.snap.session_stats;
    let wr_str = if ss.matches_won + ss.matches_lost == 0 {
        "—".to_string()
    } else {
        format!("{:.0}%", ss.winrate_pct())
    };

    let cols = [
        ("БОЁВ", format!("{}", ss.matches_played), rgba(248, 250, 252, 1.0)),
        (
            "K / D / A",
            format!("{}/{}/{}", ss.total_kills, ss.total_deaths, ss.total_assists),
            rgba(235, 242, 252, 0.98),
        ),
        ("K/D", format!("{:.2}", ss.total_kd()), rgba(50, 215, 75, 1.0)),
        (
            "В / П",
            format!("{}/{}", ss.matches_won, ss.matches_lost),
            rgba(215, 225, 240, 0.98),
        ),
        ("ВИНРЕЙТ", wr_str, rgba(100, 210, 255, 1.0)),
    ];

    let col_w = (w - 8.0 * s) / (cols.len() as f32);
    for (i, (lbl, val, col)) in cols.iter().enumerate() {
        let cx = x + 4.0 * s + (i as f32) * col_w;
        r.draw_text_shadowed(
            val,
            &r.styles.row_bold,
            rect(cx, y + 16.0 * s, col_w, 19.0 * s),
            *col,
            2,
        );
        r.draw_text_shadowed(
            lbl,
            &r.styles.metric_lbl,
            rect(cx, y + 36.0 * s, col_w, 14.0 * s),
            rgba(182, 192, 208, 0.94),
            2,
        );
    }
}

fn draw_enemy_roster_widget(
    r: &D2DRenderer,
    p: &UiRenderParams<'_>,
    sw: f32,
    sh: f32,
    s: f32,
    bg_alpha: f32,
    hits: &mut FrameHitMap,
) {
    let w = (404.0 * s).min((sw - 12.0).max(240.0));
    let enemies = &p.snap.enemies;

    let pad_x = 6.0 * s;
    let header_h = 22.0 * s;
    let row_h = 22.0 * s;
    let row_gap = 2.0 * s;
    let row_stride = row_h + row_gap;
    let footer_h = 17.0 * s;

    // Enforce a clean max widget height so the list never spills off-screen
    let max_widget_h = (sh * 0.45).clamp(168.0 * s, 340.0 * s);
    let max_rows_fit = (((max_widget_h - header_h - footer_h - 6.0 * s) / row_stride).floor()
        as usize)
        .clamp(4, 13);

    let total_count = enemies.len();
    let has_overflow = total_count > max_rows_fit;
    let max_scroll = total_count.saturating_sub(max_rows_fit);
    let scroll_offset = p.roster_scroll_offset.min(max_scroll);
    let visible_count = total_count.min(max_rows_fit);

    let body_h = if total_count == 0 {
        if p.unlocked { 24.0 * s } else { 0.0 }
    } else {
        (visible_count as f32) * row_stride + 4.0 * s + if has_overflow { footer_h } else { 0.0 }
    };
    let h = (header_h + body_h).min(max_widget_h).max(header_h);

    let x = (p.cfg.pos_enemy_roster.0 * sw).clamp(2.0, (sw - w - 2.0).max(2.0));
    let y = (p.cfg.pos_enemy_roster.1 * sh).clamp(2.0, (sh - h - 2.0).max(2.0));
    let card = rect(x, y, w, h);

    draw_widget_backdrop(r, card, bg_alpha, p.unlocked);
    hits.widget_bounds.push((WidgetId::EnemyRoster, card));

    // Strictly clip all inner content inside widget bounds so text/rows can never overflow
    r.push_clip(card);

    let rc = &p.snap.roster_counters;
    let header_stats = if rc.eliminated_enemies > 0 {
        format!(
            "Живы: {} · Уничт.: {} · Выб.: {}",
            rc.alive_enemies, rc.destroyed_enemy_vehicles, rc.eliminated_enemies
        )
    } else {
        format!(
            "Живы: {}  ·  Уничт.: {}",
            rc.alive_enemies, rc.destroyed_enemy_vehicles
        )
    };

    let count_w = if rc.eliminated_enemies > 0 {
        208.0 * s
    } else {
        156.0 * s
    };
    r.draw_text_shadowed(
        "ТЕХНИКА ПРОТИВНИКА",
        &r.styles.header,
        rect(x + pad_x, y + 1.0 * s, (w - 2.0 * pad_x - count_w).max(80.0), header_h - 2.0 * s),
        rgba(232, 239, 249, 0.98),
        0,
    );
    r.draw_text_shadowed(
        &header_stats,
        &r.styles.metric_lbl,
        rect(x + w - pad_x - count_w, y + 1.0 * s, count_w, header_h - 2.0 * s),
        rgba(176, 190, 210, 0.92),
        1,
    );

    if total_count == 0 {
        if p.unlocked {
            r.draw_line(
                x + pad_x,
                y + header_h,
                x + w - pad_x,
                y + header_h,
                1.0,
                rgba(255, 255, 255, 0.12),
            );
            r.draw_text_shadowed(
                "Список пуст (ожидание событий килл-фида)",
                &r.styles.metric_lbl,
                rect(x + pad_x, y + header_h + 2.0 * s, w - 2.0 * pad_x, 20.0 * s),
                rgba(165, 175, 192, 0.88),
                0,
            );
        }
        r.pop_clip();
        return;
    }

    r.draw_line(
        x + pad_x,
        y + header_h,
        x + w - pad_x,
        y + header_h,
        1.0,
        rgba(255, 255, 255, 0.14),
    );

    // Fixed column geometry for razor-straight vertical alignment with zero overlap
    let bar_w = 3.0 * s;
    let class_pill_w = 46.0 * s;
    let pill_h = 15.5 * s;
    let revenge_pill_w = 21.0 * s;
    let col_gap = 7.0 * s;
    let nick_w = (w * 0.30).clamp(96.0 * s, 132.0 * s);

    let list_top = y + header_h + 3.0 * s;
    let below_hidden = total_count.saturating_sub(scroll_offset + visible_count);

    for (vis_idx, row) in enemies
        .iter()
        .skip(scroll_offset)
        .take(visible_count)
        .enumerate()
    {
        let ry = list_top + (vis_idx as f32) * row_stride;
        let row_rect = rect(x + pad_x, ry, w - 2.0 * pad_x, row_h);

        // Gentle bottom-edge fade on the last visible row when more rows are hidden below,
        // and slightly softer tint on unconfirmed early-match rows before IFF anchors.
        let base_fade = if below_hidden > 0 && vis_idx + 1 == visible_count {
            0.76f32
        } else {
            1.0f32
        };
        let row_fade = if row.alive && !row.is_ally && row.is_unconfirmed {
            base_fade * 0.86
        } else {
            base_fade
        };

        let spaa_hl = p.cfg.alert_spaa.enabled;
        let cas_hl = p.cfg.alert_cas_nuke.enabled;
        let rev_hl = p.cfg.alert_revenge.enabled;

        let (accent_col, pill_bg, pill_border, pill_fg, veh_col, class_label) = if !row.alive {
            (
                rgba(130, 138, 152, 0.40 * row_fade),
                rgba(95, 102, 114, 0.16 * row_fade),
                rgba(135, 144, 158, 0.30 * row_fade),
                rgba(165, 173, 186, 0.56 * row_fade),
                rgba(166, 174, 188, 0.52 * row_fade),
                "✕ УН.",
            )
        } else if row.is_ally {
            (
                rgba(64, 156, 255, 0.92 * row_fade),
                rgba(64, 156, 255, 0.20 * row_fade),
                rgba(96, 176, 255, 0.65 * row_fade),
                rgba(165, 214, 255, 0.98 * row_fade),
                rgba(155, 206, 255, 0.96 * row_fade),
                "СОЮЗ",
            )
        } else {
            match row.category {
                ThreatCategory::Spaa => {
                    let lbl = if row.is_unconfirmed { "ЗСУ?" } else { "ЗСУ" };
                    if spaa_hl {
                        let (a, bg, brd, fg, veh) =
                            alert_accent_palette(p.cfg.alert_spaa.color, row_fade, 0.24);
                        (a, bg, brd, fg, veh, lbl)
                    } else {
                        (
                            rgba(165, 178, 196, 0.72 * row_fade),
                            rgba(148, 162, 182, 0.14 * row_fade),
                            rgba(165, 178, 196, 0.34 * row_fade),
                            rgba(196, 206, 222, 0.90 * row_fade),
                            rgba(244, 247, 252, 0.98 * row_fade),
                            lbl,
                        )
                    }
                }
                ThreatCategory::NukeCarrier => {
                    if cas_hl {
                        let (a, bg, brd, fg, veh) =
                            alert_accent_palette(p.cfg.alert_cas_nuke.color, row_fade, 0.28);
                        (a, bg, brd, fg, veh, "☢ ЯДР")
                    } else {
                        (
                            rgba(90, 205, 255, 0.96 * row_fade),
                            rgba(90, 205, 255, 0.16 * row_fade),
                            rgba(110, 215, 255, 0.56 * row_fade),
                            rgba(176, 232, 255, 0.98 * row_fade),
                            rgba(178, 232, 255, 0.98 * row_fade),
                            "☢ ЯДР",
                        )
                    }
                }
                ThreatCategory::DangerousCas => {
                    let lbl = if row.is_unconfirmed { "CAS?" } else { "CAS" };
                    if cas_hl {
                        let (a, bg, brd, fg, veh) =
                            alert_accent_palette(p.cfg.alert_cas_nuke.color, row_fade, 0.22);
                        (a, bg, brd, fg, veh, lbl)
                    } else {
                        (
                            rgba(90, 205, 255, 0.96 * row_fade),
                            rgba(90, 205, 255, 0.16 * row_fade),
                            rgba(110, 215, 255, 0.56 * row_fade),
                            rgba(176, 232, 255, 0.98 * row_fade),
                            rgba(178, 232, 255, 0.98 * row_fade),
                            lbl,
                        )
                    }
                }
                ThreatCategory::AtgmHeli => {
                    let lbl = if row.is_unconfirmed { "ПТУР?" } else { "ПТУР" };
                    if cas_hl {
                        let (a, bg, brd, fg, veh) =
                            alert_accent_palette(p.cfg.alert_cas_nuke.color, row_fade, 0.22);
                        (a, bg, brd, fg, veh, lbl)
                    } else {
                        (
                            rgba(90, 205, 255, 0.96 * row_fade),
                            rgba(90, 205, 255, 0.16 * row_fade),
                            rgba(110, 215, 255, 0.56 * row_fade),
                            rgba(176, 232, 255, 0.98 * row_fade),
                            rgba(178, 232, 255, 0.98 * row_fade),
                            lbl,
                        )
                    }
                }
                ThreatCategory::StandardAir => (
                    rgba(90, 205, 255, 0.96 * row_fade),
                    rgba(90, 205, 255, 0.16 * row_fade),
                    rgba(110, 215, 255, 0.56 * row_fade),
                    rgba(176, 232, 255, 0.98 * row_fade),
                    rgba(178, 232, 255, 0.98 * row_fade),
                    if row.is_unconfirmed { "АВИА?" } else { "АВИА" },
                ),
                ThreatCategory::Ground => (
                    rgba(165, 178, 196, 0.72 * row_fade),
                    rgba(148, 162, 182, 0.14 * row_fade),
                    rgba(165, 178, 196, 0.34 * row_fade),
                    rgba(196, 206, 222, 0.90 * row_fade),
                    rgba(244, 247, 252, 0.98 * row_fade),
                    if row.is_unconfirmed { "БРОН?" } else { "БРОН" },
                ),
            }
        };

        // Subtle translucent row highlight when card backdrop is active (or faint warning for top threats)
        if bg_alpha > 0.01 {
            let row_tint = if rev_hl && row.alive && !row.is_ally && row.is_revenge_threat {
                let [rr, rg, rb] = p.cfg.alert_revenge.color;
                rgba(rr, rg, rb, 0.11 * row_fade)
            } else if spaa_hl && row.alive && !row.is_ally && row.category == ThreatCategory::Spaa {
                let [sr, sg, sb] = p.cfg.alert_spaa.color;
                rgba(sr, sg, sb, 0.09 * row_fade)
            } else if cas_hl
                && row.alive
                && !row.is_ally
                && row.category.is_high_priority_cas_or_nuke()
            {
                let [cr, cg, cb] = p.cfg.alert_cas_nuke.color;
                rgba(cr, cg, cb, 0.09 * row_fade)
            } else if vis_idx % 2 == 1 {
                rgba(255, 255, 255, 0.03 * row_fade)
            } else {
                rgba(0, 0, 0, 0.0)
            };
            r.fill_round_rect(row_rect, 3.5, row_tint);
        }

        // 1. Left priority accent bar
        r.fill_round_rect(
            rect(
                row_rect.left,
                row_rect.top + 3.0 * s,
                bar_w,
                (row_h - 6.0 * s).max(4.0),
            ),
            1.5,
            accent_col,
        );

        let mut cursor_x = row_rect.left + bar_w + 5.0 * s;
        let pill_y = row_rect.top + (row_h - pill_h) * 0.5;

        // 2. Class indicator badge pill
        let class_pill = rect(cursor_x, pill_y, class_pill_w, pill_h);
        r.fill_round_rect(class_pill, 3.5, pill_bg);
        r.stroke_round_rect(class_pill, 3.5, 0.9, pill_border);
        r.draw_text_styled(
            class_label,
            &r.styles.badge_sm,
            class_pill,
            pill_fg,
            2,
            false,
        );
        cursor_x += class_pill_w + 5.0 * s;

        // 3. Revenge threat warning badge (for alive revenge killers when Revenge Tracker is enabled)
        if rev_hl && row.alive && row.is_revenge_threat {
            let [rr, rg, rb] = p.cfg.alert_revenge.color;
            let rev_pill = rect(cursor_x, pill_y, revenge_pill_w, pill_h);
            r.fill_round_rect(rev_pill, 3.5, rgba(rr, rg, rb, 0.24 * row_fade));
            r.stroke_round_rect(
                rev_pill,
                3.5,
                1.0,
                rgba(
                    mix_u8(rr, 255, 0.16),
                    mix_u8(rg, 255, 0.16),
                    mix_u8(rb, 255, 0.16),
                    0.92 * row_fade,
                ),
            );
            r.draw_text_styled(
                "⚠",
                &r.styles.badge,
                rev_pill,
                rgba(
                    mix_u8(rr, 255, 0.30),
                    mix_u8(rg, 255, 0.30),
                    mix_u8(rb, 255, 0.30),
                    1.0 * row_fade,
                ),
                2,
                false,
            );
            cursor_x += revenge_pill_w + 5.0 * s;
        }

        // 4. Right column: Player Nickname (muted, right-aligned, ellipsis-trimmed)
        let nick_x = row_rect.right - nick_w - 2.0 * s;
        let nick_col = if !row.alive {
            rgba(150, 158, 172, 0.44 * row_fade)
        } else {
            rgba(184, 196, 214, 0.80 * row_fade)
        };
        r.draw_text_styled(
            &row.display_name,
            &r.styles.row_nick,
            rect(nick_x, row_rect.top, nick_w, row_h),
            nick_col,
            1,
            !row.alive,
        );

        // 5. Primary column: Vehicle Name (left-aligned, bold for enabled threats, ellipsis-trimmed, zero overlap)
        let veh_w = (nick_x - col_gap - cursor_x).max(48.0 * s);
        let threat_active = (rev_hl && row.is_revenge_threat)
            || (spaa_hl && row.category == ThreatCategory::Spaa)
            || (cas_hl && row.category.is_high_priority_cas_or_nuke())
            || row.category == ThreatCategory::StandardAir;
        let use_bold = row.alive && threat_active;
        r.draw_text_styled(
            &row.vehicle,
            if use_bold {
                &r.styles.row_bold
            } else {
                &r.styles.row_main
            },
            rect(cursor_x, row_rect.top, veh_w, row_h),
            veh_col,
            0,
            !row.alive,
        );
    }

    if has_overflow {
        let footer_y = y + h - footer_h;
        r.draw_line(
            x + pad_x,
            footer_y,
            x + w - pad_x,
            footer_y,
            1.0,
            rgba(255, 255, 255, 0.10),
        );
        let overflow_txt = if scroll_offset > 0 && below_hidden > 0 {
            format!("▲ выше: {}  ·  ▼ ещё: {}", scroll_offset, below_hidden)
        } else if scroll_offset > 0 {
            format!("▲ выше: {} техн.", scroll_offset)
        } else {
            format!("▼ ещё {} техн. (показаны главные угрозы)", below_hidden)
        };
        r.draw_text_shadowed(
            &overflow_txt,
            &r.styles.metric_lbl,
            rect(x + pad_x, footer_y + 1.0 * s, w - 2.0 * pad_x, footer_h - 1.0 * s),
            rgba(166, 180, 200, 0.88),
            2,
        );
    }

    r.pop_clip();
}

fn draw_tactical_widget(
    r: &D2DRenderer,
    p: &UiRenderParams<'_>,
    sw: f32,
    sh: f32,
    s: f32,
    bg_alpha: f32,
    hits: &mut FrameHitMap,
) {
    let w = (412.0 * s).min((sw - 12.0).max(260.0));
    let pad = 7.0 * s;
    let line_h = 17.5 * s;
    let advice_h = 34.0 * s;
    let header_h = 21.0 * s;
    let h = header_h + 7.0 * line_h + advice_h + 10.0 * s;

    let x = (p.cfg.pos_tactical_hud.0 * sw).clamp(2.0, (sw - w - 2.0).max(2.0));
    let y = (p.cfg.pos_tactical_hud.1 * sh).clamp(2.0, (sh - h - 2.0).max(2.0));
    let card = rect(x, y, w, h);

    draw_widget_backdrop(r, card, bg_alpha, p.unlocked);
    hits.widget_bounds.push((WidgetId::TacticalHud, card));

    r.push_clip(card);

    let tac = &p.snap.tactical;

    // Header
    r.draw_text_shadowed(
        "ТАКТИКА · ОВ И ПОДВЕСЫ",
        &r.styles.header,
        rect(x + pad, y + 1.0 * s, w - 2.0 * pad - 96.0 * s, header_h - 2.0 * s),
        rgba(232, 239, 249, 0.98),
        0,
    );

    if p.unlocked {
        let btn = rect(x + w - pad - 92.0 * s, y + 2.0 * s, 92.0 * s, 16.0 * s);
        r.fill_round_rect(btn, 3.5, rgba(76, 166, 255, 0.24));
        r.stroke_round_rect(btn, 3.5, 1.0, rgba(76, 166, 255, 0.78));
        r.draw_text_shadowed(
            "НОВЫЙ БОЙ",
            &r.styles.badge_sm,
            btn,
            rgba(165, 218, 255, 1.0),
            2,
        );
        hits.controls
            .push((InteractiveControl::ResetMatchTacticsBtn, btn));
    } else if tac.scout_airstrike_active {
        let badge = rect(x + w - pad - 82.0 * s, y + 2.5 * s, 82.0 * s, 15.0 * s);
        r.fill_round_rect(badge, 3.5, rgba(50, 215, 75, 0.20));
        r.stroke_round_rect(badge, 3.5, 0.9, rgba(50, 215, 75, 0.75));
        r.draw_text_shadowed(
            "АВИАУДАР",
            &r.styles.badge_sm,
            badge,
            rgba(110, 245, 138, 1.0),
            2,
        );
    }

    r.draw_line(
        x + pad,
        y + header_h,
        x + w - pad,
        y + header_h,
        1.0,
        rgba(255, 255, 255, 0.14),
    );

    let mut cy = y + header_h + 3.0 * s;
    let lbl_w = 136.0 * s;
    let val_x = x + pad + lbl_w + 4.0 * s;
    let val_w = (w - 2.0 * pad - lbl_w - 4.0 * s).max(80.0);

    let draw_kv = |label: &str, value: &str, val_col, bold: bool, row_y: f32| {
        r.draw_text_shadowed(
            label,
            &r.styles.metric_lbl,
            rect(x + pad, row_y, lbl_w, line_h),
            rgba(176, 190, 210, 0.94),
            0,
        );
        r.draw_text_shadowed(
            value,
            if bold {
                &r.styles.row_bold
            } else {
                &r.styles.row_nick
            },
            rect(val_x, row_y, val_w, line_h),
            val_col,
            0,
        );
    };

    // 1. Баланс ОВ
    let bal_str = tac
        .sp_balance
        .map(|v| format!("{} ОВ", v))
        .unwrap_or_else(|| "—".to_string());
    draw_kv("Баланс ОВ:", &bal_str, rgba(255, 214, 10, 1.0), true, cy);
    cy += line_h;

    // 2. Выбор / Активная техника в бою
    let choice_lbl = if tac.in_active_vehicle {
        "В бою:"
    } else {
        "Выбор:"
    };
    let choice_str = if tac.selected_vehicle == "—" || tac.selected_vehicle.is_empty() {
        "— | Класс: —".to_string()
    } else {
        format!("{} | Класс: {}", tac.selected_vehicle, tac.selected_class)
    };
    let choice_col = if tac.in_active_vehicle {
        rgba(122, 244, 160, 0.98)
    } else {
        rgba(244, 247, 252, 0.98)
    };
    draw_kv(choice_lbl, &choice_str, choice_col, true, cy);
    cy += line_h;

    // 3. Подвесы авиации (из базы)
    let loadout_txt = if tac.loadout_line.is_empty() {
        "Не применимо"
    } else {
        tac.loadout_line.as_str()
    };
    draw_kv(
        "Подвесы (из базы):",
        loadout_txt,
        rgba(140, 218, 255, 0.98),
        false,
        cy,
    );
    cy += line_h;

    // 4. Модификаторы цены
    let mod_txt = if tac.price_modifiers_line.is_empty() {
        "Базовая цена"
    } else {
        tac.price_modifiers_line.as_str()
    };
    draw_kv(
        "Модификаторы цены:",
        mod_txt,
        rgba(225, 232, 244, 0.94),
        false,
        cy,
    );
    cy += line_h;

    // 5. Списание
    let ded_str = tac
        .deduction_sp
        .map(|v| format!("-{} ОВ", v))
        .unwrap_or_else(|| "—".to_string());
    draw_kv(
        "Списание:",
        &ded_str,
        if tac.is_insufficient {
            rgba(255, 96, 86, 1.0)
        } else {
            rgba(244, 247, 252, 0.98)
        },
        true,
        cy,
    );
    cy += line_h;

    // 6. Итог
    let outcome_col = if tac.is_insufficient {
        rgba(255, 86, 78, 1.0)
    } else if tac.sp_balance.is_some() && tac.deduction_sp.is_some() {
        rgba(72, 230, 110, 1.0)
    } else {
        rgba(195, 206, 222, 0.92)
    };
    let outcome_txt = if tac.outcome_text.is_empty() {
        "Ожидание экрана возрождения"
    } else {
        tac.outcome_text.as_str()
    };
    draw_kv("Итог:", outcome_txt, outcome_col, true, cy);
    cy += line_h;

    // 7. Выбывшие игроки (HUD отключения + Tab)
    let has_elim_data = tac.tab_seen
        || !tac.eliminated_enemies.is_empty()
        || !tac.eliminated_allies.is_empty();
    let tab_str = if !has_elim_data {
        "Нет данных (откройте Tab)".to_string()
    } else if tac.eliminated_enemies.is_empty() && tac.eliminated_allies.is_empty() {
        "Враги: 0 | Союзн.: 0".to_string()
    } else if tac.eliminated_enemies.is_empty() {
        format!(
            "Враги: 0 | Союзн.: {} ({})",
            tac.eliminated_allies.len(),
            tac.eliminated_allies.join(", ")
        )
    } else {
        format!(
            "Враги: {} | Союзн.: {} — {}",
            tac.eliminated_enemies.len(),
            tac.eliminated_allies.len(),
            tac.eliminated_enemies.join(", ")
        )
    };
    draw_kv(
        "Выбывшие (HUD/Tab):",
        &tab_str,
        rgba(202, 212, 226, 0.92),
        false,
        cy,
    );
    cy += line_h + 2.0 * s;

    // 8. Тактическая подсказка (wrapped 2-line tactical block)
    r.draw_line(
        x + pad,
        cy,
        x + w - pad,
        cy,
        1.0,
        rgba(255, 255, 255, 0.10),
    );
    cy += 3.0 * s;
    let advice_txt = if tac.tactical_advice.is_empty() {
        "Подсказка: откройте экран возрождения или Tab.".to_string()
    } else {
        format!("Совет: {}", tac.tactical_advice)
    };
    r.draw_text_shadowed(
        &advice_txt,
        &r.styles.body_wrap,
        rect(x + pad, cy, w - 2.0 * pad, advice_h),
        if tac.is_insufficient {
            rgba(255, 198, 72, 1.0)
        } else {
            rgba(218, 234, 252, 0.98)
        },
        0,
    );

    r.pop_clip();
}

fn draw_settings_panel(
    r: &D2DRenderer,
    p: &UiRenderParams<'_>,
    sw: f32,
    sh: f32,
    s: f32,
    hits: &mut FrameHitMap,
) {
    let w = (426.0 * s).min(sw - 16.0);
    let update_block_h = match p.updater.state {
        UpdateCheckState::Available => 98.0,
        UpdateCheckState::Error => 78.0,
        UpdateCheckState::Downloading | UpdateCheckState::Installing => 72.0,
        _ => 64.0,
    };
    let active_drawer = p
        .expanded_alert
        .filter(|&cue| p.cfg.alert_rule(cue).enabled);
    let alert_drawer_h = if active_drawer.is_some() { 94.0 } else { 0.0 };
    let h = ((558.0 + alert_drawer_h + update_block_h) * s).min(sh - 16.0);
    let x = (p.cfg.pos_settings_panel.0 * sw).clamp(8.0, (sw - w - 8.0).max(8.0));
    let y = (p.cfg.pos_settings_panel.1 * sh).clamp(8.0, (sh - h - 8.0).max(8.0));
    let panel = rect(x, y, w, h);

    r.fill_round_rect(panel, 8.0, rgba(15, 19, 28, 0.96));
    r.stroke_round_rect(panel, 8.0, 1.4, rgba(76, 166, 255, 0.70));
    hits.widget_bounds.push((WidgetId::SettingsPanel, panel));
    r.push_clip(panel);

    let pad = 14.0 * s;
    let mut cy = y + 10.0 * s;

    r.draw_text_shadowed(
        "WT PULSE · НАСТРОЙКИ ОВЕРЛЕЯ",
        &r.styles.header,
        rect(x + pad, cy, w * 0.60, 22.0 * s),
        rgba(240, 246, 255, 1.0),
        0,
    );

    let lock_btn = rect(x + w - 136.0 * s - pad, cy, 136.0 * s, 23.0 * s);
    r.fill_round_rect(lock_btn, 5.0, rgba(48, 209, 88, 0.26));
    r.stroke_round_rect(lock_btn, 5.0, 1.2, rgba(48, 209, 88, 0.88));
    r.draw_text_shadowed(
        "ЗАКРЕПИТЬ В ИГРЕ",
        &r.styles.badge,
        lock_btn,
        rgba(110, 245, 140, 1.0),
        2,
    );
    hits.controls
        .push((InteractiveControl::LockOverlayBtn, lock_btn));

    cy += 26.0 * s;
    r.draw_text_shadowed(
        "Перетаскивайте виджеты мышью. Вне настроек оверлей виден строго поверх окна War Thunder.",
        &r.styles.metric_lbl,
        rect(x + pad, cy, w - 2.0 * pad, 15.0 * s),
        rgba(155, 168, 188, 0.92),
        0,
    );
    cy += 19.0 * s;

    // 1. Player Nickname Input
    r.draw_text_shadowed(
        "Ваш никнейм в War Thunder (без полкового тега):",
        &r.styles.small,
        rect(x + pad, cy, w - 2.0 * pad, 17.0 * s),
        rgba(212, 222, 238, 0.96),
        0,
    );
    cy += 19.0 * s;

    let input_box = rect(x + pad, cy, w - 2.0 * pad, 27.0 * s);
    r.fill_round_rect(input_box, 5.0, rgba(8, 11, 16, 0.92));
    r.stroke_round_rect(
        input_box,
        5.0,
        if p.nickname_focused { 1.5 } else { 1.0 },
        if p.nickname_focused {
            rgba(76, 166, 255, 0.95)
        } else {
            rgba(255, 255, 255, 0.20)
        },
    );
    let nick_display = if p.cfg.player_nickname.is_empty() && !p.nickname_focused {
        "Нажмите сюда и введите ник (Ctrl+V)...".to_string()
    } else if p.nickname_focused {
        format!("{}|", p.cfg.player_nickname)
    } else {
        p.cfg.player_nickname.clone()
    };
    r.draw_text_shadowed(
        &nick_display,
        &r.styles.row_main,
        rect(
            input_box.left + 9.0 * s,
            input_box.top,
            (input_box.right - input_box.left) - 18.0 * s,
            27.0 * s,
        ),
        if p.cfg.player_nickname.is_empty() && !p.nickname_focused {
            rgba(128, 140, 158, 0.85)
        } else {
            rgba(248, 250, 252, 0.98)
        },
        0,
    );
    hits.controls
        .push((InteractiveControl::NicknameInputBox, input_box));
    cy += 33.0 * s;

    // 2. Sliders: Background Tint (0% default) & UI Scale
    draw_slider_row(
        r,
        x + pad,
        cy,
        w - 2.0 * pad,
        s,
        "Фон плашек (0% = прозр.)",
        &format!("{:.0}%", p.cfg.opacity * 100.0),
        p.cfg.opacity / 0.92,
        InteractiveControl::OpacitySlider,
        hits,
    );
    cy += 25.0 * s;

    draw_slider_row(
        r,
        x + pad,
        cy,
        w - 2.0 * pad,
        s,
        "Масштаб интерфейса",
        &format!("{:.0}%", p.cfg.ui_scale * 100.0),
        (p.cfg.ui_scale - 0.75) / 0.85,
        InteractiveControl::ScaleSlider,
        hits,
    );
    cy += 28.0 * s;

    // 3. Module Checkboxes
    let half_w = (w - 2.0 * pad - 8.0 * s) * 0.5;
    draw_checkbox(
        r,
        rect(x + pad, cy, half_w, 21.0 * s),
        s,
        "Список врагов",
        p.cfg.show_enemy_roster,
        InteractiveControl::ToggleEnemyRoster,
        hits,
    );
    draw_checkbox(
        r,
        rect(x + pad + half_w + 8.0 * s, cy, half_w, 21.0 * s),
        s,
        "Уничтоженные (15с)",
        p.cfg.show_dead_enemies,
        InteractiveControl::ToggleDeadEnemies,
        hits,
    );
    cy += 23.0 * s;

    draw_checkbox(
        r,
        rect(x + pad, cy, half_w, 21.0 * s),
        s,
        "HUD боя (K/D/A + Очки)",
        p.cfg.show_kda_hud,
        InteractiveControl::ToggleKdaHud,
        hits,
    );
    draw_checkbox(
        r,
        rect(x + pad + half_w + 8.0 * s, cy, half_w, 21.0 * s),
        s,
        "Статистика сессии",
        p.cfg.show_session_stats,
        InteractiveControl::ToggleSessionStats,
        hits,
    );
    cy += 23.0 * s;

    draw_checkbox(
        r,
        rect(x + pad, cy, half_w, 21.0 * s),
        s,
        "Скрывать в ангаре",
        p.cfg.auto_hide_in_hangar,
        InteractiveControl::ToggleAutoHideHangar,
        hits,
    );
    draw_checkbox(
        r,
        rect(x + pad + half_w + 8.0 * s, cy, half_w, 21.0 * s),
        s,
        "Показывать союзников",
        p.cfg.show_allies_in_roster,
        InteractiveControl::ToggleShowAllies,
        hits,
    );
    cy += 23.0 * s;

    draw_checkbox(
        r,
        rect(x + pad, cy, half_w, 21.0 * s),
        s,
        "Тактика (ОВ / Подвесы)",
        p.cfg.show_tactical_hud,
        InteractiveControl::ToggleTacticalHud,
        hits,
    );
    draw_checkbox(
        r,
        rect(x + pad + half_w + 8.0 * s, cy, half_w, 21.0 * s),
        s,
        "OCR экрана (ОВ и Tab)",
        p.cfg.enable_screen_ocr,
        InteractiveControl::ToggleScreenOcr,
        hits,
    );
    cy += 26.0 * s;

    r.draw_line(
        x + pad,
        cy,
        x + w - pad,
        cy,
        1.0,
        rgba(255, 255, 255, 0.10),
    );
    cy += 6.0 * s;

    // 4. Modernized Alerts & Sound Cues (per-alert toggles, sound switch, inline drawer)
    draw_toggle_switch(
        r,
        rect(x + pad, cy, w - 2.0 * pad, 21.0 * s),
        s,
        "Звуковые сигналы (общий)",
        p.cfg.sound_enabled,
        false,
        rgba(52, 199, 89, 0.94),
        InteractiveControl::ToggleSoundMaster,
        hits,
    );
    cy += 23.0 * s;

    draw_slider_row(
        r,
        x + pad,
        cy,
        w - 2.0 * pad,
        s,
        "Общая громкость",
        &format!("{:.0}%", p.cfg.sound_volume * 100.0),
        p.cfg.sound_volume,
        InteractiveControl::VolumeSlider,
        hits,
    );
    cy += 26.0 * s;

    let alert_rows = [
        ("Вражеская ЗСУ (SPAA)", SoundCueKind::SpaaDetected),
        ("Опасная авиация / Ядерка", SoundCueKind::CasOrNukeDetected),
        ("Трекер «Мстителя»", SoundCueKind::RevengeThreat),
    ];

    for (label, cue) in alert_rows {
        let rule = p.cfg.alert_rule(cue);
        let is_expanded = active_drawer == Some(cue);
        cy += draw_alert_rule_row(
            r,
            x + pad,
            cy,
            w - 2.0 * pad,
            s,
            label,
            cue,
            rule,
            p.cfg.sound_enabled,
            is_expanded,
            hits,
        );
        if is_expanded {
            cy += draw_alert_settings_drawer(r, x + pad, cy, w - 2.0 * pad, s, cue, rule, hits);
        }
    }

    cy += 4.0 * s;
    r.draw_line(
        x + pad,
        cy,
        x + w - pad,
        cy,
        1.0,
        rgba(255, 255, 255, 0.10),
    );
    cy += 6.0 * s;

    // 5. Global Hotkeys
    let vis_lbl = if p.hk_capture == HotkeyCaptureTarget::ToggleVisible {
        "Нажмите клавиши...".to_string()
    } else {
        p.cfg.hotkey_toggle_visible.format_label()
    };
    draw_hotkey_row(
        r,
        x + pad,
        cy,
        w - 2.0 * pad,
        s,
        "Скрыть / Показать оверлей:",
        &vis_lbl,
        p.hk_capture == HotkeyCaptureTarget::ToggleVisible,
        InteractiveControl::RebindVisibleHotkey,
        hits,
    );
    cy += 24.0 * s;

    let lock_lbl = if p.hk_capture == HotkeyCaptureTarget::ToggleLock {
        "Нажмите клавиши...".to_string()
    } else {
        p.cfg.hotkey_toggle_lock.format_label()
    };
    draw_hotkey_row(
        r,
        x + pad,
        cy,
        w - 2.0 * pad,
        s,
        "Режим ред. / Настройки:",
        &lock_lbl,
        p.hk_capture == HotkeyCaptureTarget::ToggleLock,
        InteractiveControl::RebindLockHotkey,
        hits,
    );
    cy += 28.0 * s;

    // 6. Dedicated Reset Actions: New Match Tactics (keeps presets!) & Reset Session
    let reset_gap = 6.0 * s;
    let reset_half_w = (w - 2.0 * pad - reset_gap) * 0.5;
    let new_match_btn = rect(x + pad, cy, reset_half_w, 24.0 * s);
    r.fill_round_rect(new_match_btn, 4.5, rgba(76, 166, 255, 0.16));
    r.stroke_round_rect(new_match_btn, 4.5, 1.1, rgba(76, 166, 255, 0.70));
    r.draw_text_shadowed(
        "НОВЫЙ БОЙ (СБРОС ОВ)",
        &r.styles.badge,
        new_match_btn,
        rgba(155, 212, 255, 1.0),
        2,
    );
    hits.controls
        .push((InteractiveControl::ResetMatchTacticsBtn, new_match_btn));

    let reset_btn = rect(x + pad + reset_half_w + reset_gap, cy, reset_half_w, 24.0 * s);
    r.fill_round_rect(reset_btn, 4.5, rgba(255, 149, 0, 0.16));
    r.stroke_round_rect(reset_btn, 4.5, 1.1, rgba(255, 159, 10, 0.68));
    r.draw_text_shadowed(
        "СБРОСИТЬ СЕССИЮ",
        &r.styles.badge,
        reset_btn,
        rgba(255, 198, 96, 1.0),
        2,
    );
    hits.controls
        .push((InteractiveControl::ResetSessionBtn, reset_btn));
    cy += 30.0 * s;

    // 7. Auto-Updater Section (isolated DynamicIsland-style update card)
    cy += draw_update_block(r, x + pad, cy, w - 2.0 * pad, s, p.updater, hits) + 6.0 * s;

    // 8. Footer Buttons
    let btn_gap = 6.0 * s;
    let btn_w = (w - 2.0 * pad - 2.0 * btn_gap) / 3.0;
    let footer_btns = [
        (
            "ПАПКА JSON БАЗ",
            InteractiveControl::OpenDataFolderBtn,
            rgba(255, 255, 255, 0.08),
            rgba(210, 224, 245, 0.98),
        ),
        (
            "ОБНОВИТЬ JSON",
            InteractiveControl::ReloadJsonBtn,
            rgba(76, 166, 255, 0.18),
            rgba(130, 200, 255, 1.0),
        ),
        (
            "ВЫХОД",
            InteractiveControl::ExitAppBtn,
            rgba(255, 69, 58, 0.20),
            rgba(255, 130, 120, 1.0),
        ),
    ];

    for (idx, (txt, ctrl, bg, fg)) in footer_btns.into_iter().enumerate() {
        let bx = x + pad + (idx as f32) * (btn_w + btn_gap);
        let b_rect = rect(bx, cy, btn_w, 24.0 * s);
        r.fill_round_rect(b_rect, 4.5, bg);
        r.stroke_round_rect(b_rect, 4.5, 1.0, rgba(255, 255, 255, 0.18));
        r.draw_text_shadowed(txt, &r.styles.badge, b_rect, fg, 2);
        hits.controls.push((ctrl, b_rect));
    }

    if let Some(toast) = p.status_toast {
        r.draw_text_shadowed(
            toast,
            &r.styles.metric_lbl,
            rect(x + pad, y + h - 18.0 * s, w - 2.0 * pad, 15.0 * s),
            rgba(80, 225, 120, 0.98),
            2,
        );
    }

    r.pop_clip();
}

/// Renders the self-contained Updates card inside the Settings panel.
fn draw_update_block(
    r: &D2DRenderer,
    x: f32,
    y: f32,
    w: f32,
    s: f32,
    upd: &UpdateSnapshot,
    hits: &mut FrameHitMap,
) -> f32 {
    let block_h = match upd.state {
        UpdateCheckState::Available => 98.0 * s,
        UpdateCheckState::Error => 78.0 * s,
        UpdateCheckState::Downloading | UpdateCheckState::Installing => 72.0 * s,
        _ => 64.0 * s,
    };

    let card = rect(x, y, w, block_h);
    let border_col = match upd.state {
        UpdateCheckState::Available => rgba(52, 211, 153, 0.72),
        UpdateCheckState::Downloading | UpdateCheckState::Installing => rgba(76, 166, 255, 0.80),
        UpdateCheckState::Error => rgba(255, 96, 86, 0.65),
        _ => rgba(255, 255, 255, 0.14),
    };
    r.fill_round_rect(card, 5.5, rgba(9, 12, 18, 0.82));
    r.stroke_round_rect(card, 5.5, 1.0, border_col);

    let pad = 8.0 * s;
    let inner_w = w - 2.0 * pad;
    let mut cy = y + 5.0 * s;

    // Header: Title + Current version
    r.draw_text_shadowed(
        "ОБНОВЛЕНИЯ ПРИЛОЖЕНИЯ",
        &r.styles.badge,
        rect(x + pad, cy, inner_w - 86.0 * s, 15.0 * s),
        rgba(210, 222, 240, 0.96),
        0,
    );
    r.draw_text_shadowed(
        &format!("v{}", upd.current_version),
        &r.styles.badge,
        rect(x + w - pad - 82.0 * s, cy, 82.0 * s, 15.0 * s),
        if upd.state == UpdateCheckState::Available {
            rgba(110, 245, 155, 1.0)
        } else {
            rgba(148, 162, 184, 0.92)
        },
        1,
    );
    cy += 16.0 * s;

    match upd.state {
        UpdateCheckState::Idle => {
            r.draw_text_shadowed(
                "Проверка релизов GitHub вручную или при запуске",
                &r.styles.metric_lbl,
                rect(x + pad, cy, inner_w, 14.0 * s),
                rgba(160, 174, 194, 0.92),
                0,
            );
            cy += 16.0 * s;
            let btn = rect(x + pad, cy, inner_w, 21.0 * s);
            r.fill_round_rect(btn, 4.0, rgba(76, 166, 255, 0.18));
            r.stroke_round_rect(btn, 4.0, 1.0, rgba(76, 166, 255, 0.72));
            r.draw_text_shadowed(
                "ПРОВЕРИТЬ ОБНОВЛЕНИЯ",
                &r.styles.badge,
                btn,
                rgba(160, 218, 255, 1.0),
                2,
            );
            hits.controls.push((InteractiveControl::CheckUpdatesBtn, btn));
        }
        UpdateCheckState::Checking => {
            r.draw_text_shadowed(
                "Проверка...",
                &r.styles.small,
                rect(x + pad, cy, inner_w, 16.0 * s),
                rgba(120, 200, 255, 1.0),
                0,
            );
            cy += 18.0 * s;
            let btn = rect(x + pad, cy, inner_w, 19.0 * s);
            r.fill_round_rect(btn, 4.0, rgba(255, 255, 255, 0.05));
            r.stroke_round_rect(btn, 4.0, 1.0, rgba(255, 255, 255, 0.14));
            r.draw_text_shadowed(
                "ЗАПРОС К GITHUB RELEASES...",
                &r.styles.badge_sm,
                btn,
                rgba(160, 175, 195, 0.85),
                2,
            );
        }
        UpdateCheckState::UpToDate => {
            r.draw_text_shadowed(
                "✓ Установлена последняя версия",
                &r.styles.small,
                rect(x + pad, cy, inner_w, 15.0 * s),
                rgba(82, 232, 128, 1.0),
                0,
            );
            cy += 17.0 * s;
            let btn = rect(x + pad, cy, inner_w, 20.0 * s);
            r.fill_round_rect(btn, 4.0, rgba(255, 255, 255, 0.07));
            r.stroke_round_rect(btn, 4.0, 1.0, rgba(255, 255, 255, 0.22));
            r.draw_text_shadowed(
                "ПРОВЕРИТЬ ОБНОВЛЕНИЯ",
                &r.styles.badge,
                btn,
                rgba(212, 224, 244, 0.96),
                2,
            );
            hits.controls.push((InteractiveControl::CheckUpdatesBtn, btn));
        }
        UpdateCheckState::NoReleases => {
            r.draw_text_shadowed(
                "Релизы на GitHub пока не найдены",
                &r.styles.small,
                rect(x + pad, cy, inner_w, 15.0 * s),
                rgba(255, 198, 72, 0.96),
                0,
            );
            cy += 17.0 * s;
            let btn = rect(x + pad, cy, inner_w, 20.0 * s);
            r.fill_round_rect(btn, 4.0, rgba(255, 255, 255, 0.07));
            r.stroke_round_rect(btn, 4.0, 1.0, rgba(255, 255, 255, 0.22));
            r.draw_text_shadowed(
                "ПРОВЕРИТЬ ОБНОВЛЕНИЯ",
                &r.styles.badge,
                btn,
                rgba(212, 224, 244, 0.96),
                2,
            );
            hits.controls.push((InteractiveControl::CheckUpdatesBtn, btn));
        }
        UpdateCheckState::Available => {
            r.draw_text_shadowed(
                &format!(
                    "Доступна новая версия: v{} → v{}",
                    upd.current_version, upd.latest_version
                ),
                &r.styles.small,
                rect(x + pad, cy, inner_w, 15.0 * s),
                rgba(98, 245, 156, 1.0),
                0,
            );
            cy += 16.0 * s;

            let notes = if upd.release_notes.is_empty() {
                "Улучшения стабильности и синхронизации.".to_string()
            } else {
                upd.release_notes.clone()
            };
            r.draw_text_shadowed(
                &notes,
                &r.styles.body_wrap,
                rect(x + pad, cy, inner_w, 30.0 * s),
                rgba(196, 208, 226, 0.94),
                0,
            );
            cy += 33.0 * s;

            let gap = 6.0 * s;
            let install_w = inner_w * 0.64;
            let check_w = inner_w - install_w - gap;

            let install_btn = rect(x + pad, cy, install_w, 22.0 * s);
            r.fill_round_rect(install_btn, 4.0, rgba(48, 209, 88, 0.28));
            r.stroke_round_rect(install_btn, 4.0, 1.2, rgba(56, 228, 108, 0.92));
            r.draw_text_shadowed(
                &format!("ОБНОВИТЬ ДО v{}", upd.latest_version),
                &r.styles.badge,
                install_btn,
                rgba(128, 255, 162, 1.0),
                2,
            );
            hits.controls
                .push((InteractiveControl::InstallUpdateBtn, install_btn));

            let recheck_btn = rect(x + pad + install_w + gap, cy, check_w, 22.0 * s);
            r.fill_round_rect(recheck_btn, 4.0, rgba(255, 255, 255, 0.07));
            r.stroke_round_rect(recheck_btn, 4.0, 1.0, rgba(255, 255, 255, 0.22));
            r.draw_text_shadowed(
                "ПРОВЕРИТЬ",
                &r.styles.badge,
                recheck_btn,
                rgba(204, 218, 238, 0.95),
                2,
            );
            hits.controls
                .push((InteractiveControl::CheckUpdatesBtn, recheck_btn));
        }
        UpdateCheckState::Downloading | UpdateCheckState::Installing => {
            let prog = upd.download_progress.clamp(0.02, 1.0);
            let pct = (prog * 100.0).round() as u32;
            let label = if upd.state == UpdateCheckState::Installing {
                format!("Установка v{} и перезапуск...", upd.latest_version)
            } else {
                format!("Загрузка v{}... {}%", upd.latest_version, pct)
            };
            r.draw_text_shadowed(
                &label,
                &r.styles.small,
                rect(x + pad, cy, inner_w, 16.0 * s),
                rgba(120, 212, 255, 1.0),
                0,
            );
            cy += 20.0 * s;

            let bar_h = 8.0 * s;
            let track = rect(x + pad, cy, inner_w, bar_h);
            r.fill_round_rect(track, 4.0, rgba(255, 255, 255, 0.12));
            let fill = rect(x + pad, cy, (inner_w * prog).max(bar_h), bar_h);
            r.fill_round_rect(fill, 4.0, rgba(56, 200, 255, 0.96));
            cy += bar_h + 4.0 * s;

            r.draw_text_shadowed(
                "Настройки и статистика сессии сохраняются автоматически.",
                &r.styles.metric_lbl,
                rect(x + pad, cy, inner_w, 13.0 * s),
                rgba(154, 168, 188, 0.90),
                0,
            );
        }
        UpdateCheckState::Error => {
            let err_txt = if upd.error_text.is_empty() {
                "Не удалось проверить обновления.".to_string()
            } else {
                upd.error_text.clone()
            };
            r.draw_text_shadowed(
                &err_txt,
                &r.styles.body_wrap,
                rect(x + pad, cy, inner_w, 28.0 * s),
                rgba(255, 126, 118, 0.98),
                0,
            );
            cy += 30.0 * s;

            let (retry_ctrl, retry_lbl) = if upd.has_update && !upd.download_url.is_empty() {
                (InteractiveControl::InstallUpdateBtn, "ПОВТОРИТЬ ЗАГРУЗКУ")
            } else {
                (InteractiveControl::CheckUpdatesBtn, "ПОВТОРИТЬ ПРОВЕРКУ")
            };
            let btn = rect(x + pad, cy, inner_w, 20.0 * s);
            r.fill_round_rect(btn, 4.0, rgba(255, 96, 86, 0.20));
            r.stroke_round_rect(btn, 4.0, 1.0, rgba(255, 110, 98, 0.72));
            r.draw_text_shadowed(
                retry_lbl,
                &r.styles.badge,
                btn,
                rgba(255, 175, 168, 1.0),
                2,
            );
            hits.controls.push((retry_ctrl, btn));
        }
    }

    block_h
}

fn draw_slider_row(
    r: &D2DRenderer,
    x: f32,
    y: f32,
    w: f32,
    s: f32,
    label: &str,
    val_str: &str,
    norm: f32,
    ctrl: InteractiveControl,
    hits: &mut FrameHitMap,
) {
    draw_colored_slider_row(
        r,
        x,
        y,
        w,
        s,
        label,
        val_str,
        norm,
        rgba(76, 166, 255, 0.94),
        0.46,
        ctrl,
        hits,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_colored_slider_row(
    r: &D2DRenderer,
    x: f32,
    y: f32,
    w: f32,
    s: f32,
    label: &str,
    val_str: &str,
    norm: f32,
    fill_color: D2D1_COLOR_F,
    label_ratio: f32,
    ctrl: InteractiveControl,
    hits: &mut FrameHitMap,
) {
    let t = norm.clamp(0.0, 1.0);
    let label_w = w * label_ratio;
    r.draw_text_shadowed(
        label,
        &r.styles.small,
        rect(x, y, label_w, 19.0 * s),
        rgba(208, 218, 234, 0.96),
        0,
    );

    let val_w = 40.0 * s;
    let track_x = x + label_w + 4.0 * s;
    let track_w = (w - label_w - val_w - 8.0 * s).max(40.0);
    let hit_rect = rect(track_x, y + 2.0 * s, track_w, 15.0 * s);

    let bar_h = 4.5 * s;
    let bar_y = y + 9.5 * s - bar_h * 0.5;
    r.fill_round_rect(
        rect(track_x, bar_y, track_w, bar_h),
        bar_h * 0.5,
        rgba(255, 255, 255, 0.15),
    );
    r.fill_round_rect(
        rect(track_x, bar_y, (track_w * t).max(bar_h), bar_h),
        bar_h * 0.5,
        fill_color,
    );

    let knob_r = 5.5 * s;
    let knob_x = track_x + track_w * t - knob_r;
    r.fill_round_rect(
        rect(knob_x, y + 9.5 * s - knob_r, knob_r * 2.0, knob_r * 2.0),
        knob_r,
        rgba(245, 249, 255, 1.0),
    );

    r.draw_text_shadowed(
        val_str,
        &r.styles.badge,
        rect(x + w - val_w, y, val_w, 19.0 * s),
        rgba(175, 195, 220, 0.96),
        1,
    );

    hits.controls.push((ctrl, hit_rect));
}

#[inline]
fn mix_u8(a: u8, b: u8, t: f32) -> u8 {
    let v = (a as f32) + ((b as f32) - (a as f32)) * t.clamp(0.0, 1.0);
    v.round().clamp(0.0, 255.0) as u8
}

fn alert_accent_palette(
    rgb: [u8; 3],
    fade: f32,
    pill_bg_alpha: f32,
) -> (
    D2D1_COLOR_F,
    D2D1_COLOR_F,
    D2D1_COLOR_F,
    D2D1_COLOR_F,
    D2D1_COLOR_F,
) {
    let [r, g, b] = rgb;
    (
        rgba(r, g, b, 1.0 * fade),
        rgba(r, g, b, pill_bg_alpha * fade),
        rgba(
            mix_u8(r, 255, 0.16),
            mix_u8(g, 255, 0.16),
            mix_u8(b, 255, 0.16),
            0.80 * fade,
        ),
        rgba(
            mix_u8(r, 255, 0.38),
            mix_u8(g, 255, 0.38),
            mix_u8(b, 255, 0.38),
            1.0 * fade,
        ),
        rgba(
            mix_u8(r, 255, 0.22),
            mix_u8(g, 255, 0.22),
            mix_u8(b, 255, 0.22),
            1.0 * fade,
        ),
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_toggle_switch(
    r: &D2DRenderer,
    bounds: D2D_RECT_F,
    s: f32,
    label: &str,
    checked: bool,
    disabled: bool,
    on_color: D2D1_COLOR_F,
    ctrl: InteractiveControl,
    hits: &mut FrameHitMap,
) {
    let track_w = 28.0 * s;
    let track_h = 15.0 * s;
    let ty = bounds.top + ((bounds.bottom - bounds.top) - track_h) * 0.5;
    let track = rect(bounds.left, ty, track_w, track_h);
    let rad = track_h * 0.5;

    let alpha_mul = if disabled { 0.38 } else { 1.0 };
    if checked {
        let mut fill = on_color;
        fill.a *= alpha_mul;
        r.fill_round_rect(track, rad, fill);
    } else {
        r.fill_round_rect(track, rad, rgba(255, 255, 255, 0.14 * alpha_mul));
        r.stroke_round_rect(track, rad, 1.0, rgba(255, 255, 255, 0.28 * alpha_mul));
    }

    let knob_pad = 2.0 * s;
    let knob_d = track_h - 2.0 * knob_pad;
    let knob_x = if checked {
        track.right - knob_pad - knob_d
    } else {
        track.left + knob_pad
    };
    r.fill_round_rect(
        rect(knob_x, ty + knob_pad, knob_d, knob_d),
        knob_d * 0.5,
        rgba(248, 250, 255, if checked { 1.0 } else { 0.84 } * alpha_mul),
    );

    if !label.is_empty() {
        r.draw_text_shadowed(
            label,
            &r.styles.small,
            rect(
                bounds.left + track_w + 8.0 * s,
                bounds.top,
                (bounds.right - bounds.left - track_w - 8.0 * s).max(20.0),
                bounds.bottom - bounds.top,
            ),
            if disabled {
                rgba(155, 165, 182, 0.52)
            } else if checked {
                rgba(232, 238, 248, 0.98)
            } else {
                rgba(165, 176, 194, 0.78)
            },
            0,
        );
    }

    if !disabled {
        hits.controls.push((ctrl, bounds));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_alert_rule_row(
    r: &D2DRenderer,
    x: f32,
    y: f32,
    w: f32,
    s: f32,
    label: &str,
    cue: SoundCueKind,
    rule: &AlertRuleConfig,
    master_sound_enabled: bool,
    expanded: bool,
    hits: &mut FrameHitMap,
) -> f32 {
    let row_h = 24.0 * s;
    let gap = 4.0 * s;
    let test_w = 44.0 * s;
    let gear_w = 22.0 * s;
    let snd_w = 26.0 * s;
    let right_controls_w = snd_w + gear_w + test_w + gap * 3.0;
    let main_w = (w - right_controls_w).max(120.0 * s);

    let [ar, ag, ab] = rule.color;
    let accent = rgba(ar, ag, ab, 0.95);

    // 1. Modern Toggle Switch + Accent Dot + Label (controls feature/highlight)
    let toggle_bounds = rect(x, y, main_w, row_h);
    let track_w = 28.0 * s;
    let track_h = 15.0 * s;
    let ty = y + (row_h - track_h) * 0.5;
    let track = rect(x, ty, track_w, track_h);
    let rad = track_h * 0.5;

    if rule.enabled {
        r.fill_round_rect(track, rad, rgba(ar, ag, ab, 0.90));
    } else {
        r.fill_round_rect(track, rad, rgba(255, 255, 255, 0.12));
        r.stroke_round_rect(track, rad, 1.0, rgba(255, 255, 255, 0.25));
    }
    let knob_pad = 2.0 * s;
    let knob_d = track_h - 2.0 * knob_pad;
    let knob_x = if rule.enabled {
        track.right - knob_pad - knob_d
    } else {
        track.left + knob_pad
    };
    r.fill_round_rect(
        rect(knob_x, ty + knob_pad, knob_d, knob_d),
        knob_d * 0.5,
        rgba(248, 250, 255, if rule.enabled { 1.0 } else { 0.72 }),
    );

    // Subtle color dot next to label
    let dot_d = 6.0 * s;
    let dot_x = x + track_w + 7.0 * s;
    let dot_y = y + (row_h - dot_d) * 0.5;
    r.fill_round_rect(
        rect(dot_x, dot_y, dot_d, dot_d),
        dot_d * 0.5,
        rgba(ar, ag, ab, if rule.enabled { 0.96 } else { 0.30 }),
    );

    let label_x = dot_x + dot_d + 6.0 * s;
    r.draw_text_shadowed(
        label,
        &r.styles.small,
        rect(label_x, y, (main_w - (label_x - x)).max(24.0), row_h),
        if rule.enabled {
            rgba(232, 238, 248, 0.98)
        } else {
            rgba(148, 158, 176, 0.48)
        },
        0,
    );
    hits.controls
        .push((InteractiveControl::ToggleAlertEnabled(cue), toggle_bounds));

    // 2. Separate Sound Toggle Button (🔊 / 🔇) — dimmed & disabled when main toggle is OFF
    let btn_h = 19.0 * s;
    let btn_y = y + (row_h - btn_h) * 0.5;
    let snd_x = x + w - test_w - gap - gear_w - gap - snd_w;
    let snd_rect = rect(snd_x, btn_y, snd_w, btn_h);
    let sound_active = rule.enabled && rule.sound_enabled;
    let sound_audible = sound_active && master_sound_enabled;

    let (snd_bg, snd_brd, snd_fg, snd_icon) = if !rule.enabled {
        (
            rgba(255, 255, 255, 0.03),
            rgba(255, 255, 255, 0.09),
            rgba(140, 150, 168, 0.34),
            if rule.sound_enabled { "🔊" } else { "🔇" },
        )
    } else if sound_audible {
        (
            rgba(64, 180, 255, 0.20),
            rgba(86, 198, 255, 0.72),
            rgba(162, 224, 255, 1.0),
            "🔊",
        )
    } else if sound_active {
        // Sound enabled on item, but master switch is muted
        (
            rgba(255, 196, 0, 0.14),
            rgba(255, 196, 0, 0.45),
            rgba(245, 214, 120, 0.82),
            "🔊",
        )
    } else {
        (
            rgba(255, 90, 82, 0.10),
            rgba(255, 105, 96, 0.36),
            rgba(182, 146, 150, 0.78),
            "🔇",
        )
    };
    r.fill_round_rect(snd_rect, 4.0, snd_bg);
    r.stroke_round_rect(snd_rect, 4.0, 1.0, snd_brd);
    r.draw_text_shadowed(snd_icon, &r.styles.badge, snd_rect, snd_fg, 2);
    if rule.enabled {
        hits.controls
            .push((InteractiveControl::ToggleAlertSound(cue), snd_rect));
    }

    // 3. Compact Gear Button (⚙) — opens individual sound/volume/color settings drawer
    let gear_x = snd_x + snd_w + gap;
    let gear_rect = rect(gear_x, btn_y, gear_w, btn_h);
    let (gear_bg, gear_brd, gear_fg) = if !rule.enabled {
        (
            rgba(255, 255, 255, 0.03),
            rgba(255, 255, 255, 0.09),
            rgba(140, 150, 168, 0.34),
        )
    } else if expanded {
        (
            rgba(ar, ag, ab, 0.24),
            accent,
            rgba(248, 250, 255, 1.0),
        )
    } else {
        (
            rgba(255, 255, 255, 0.07),
            rgba(255, 255, 255, 0.20),
            rgba(204, 216, 234, 0.94),
        )
    };
    r.fill_round_rect(gear_rect, 4.0, gear_bg);
    r.stroke_round_rect(gear_rect, 4.0, 1.0, gear_brd);
    r.draw_text_shadowed("⚙", &r.styles.badge, gear_rect, gear_fg, 2);
    if rule.enabled {
        hits.controls
            .push((InteractiveControl::ExpandAlertSettings(cue), gear_rect));
    }

    // 4. «ТЕСТ» Button — plays this alert's selected sound at its individual volume (even if muted!)
    let test_x = x + w - test_w;
    let test_rect = rect(test_x, btn_y, test_w, btn_h);
    if rule.enabled {
        r.fill_round_rect(test_rect, 4.0, rgba(255, 255, 255, 0.08));
        r.stroke_round_rect(test_rect, 4.0, 1.0, rgba(255, 255, 255, 0.22));
        r.draw_text_shadowed(
            "ТЕСТ",
            &r.styles.badge,
            test_rect,
            rgba(190, 218, 255, 0.98),
            2,
        );
        hits.controls
            .push((InteractiveControl::TestSound(cue), test_rect));
    } else {
        r.fill_round_rect(test_rect, 4.0, rgba(255, 255, 255, 0.03));
        r.stroke_round_rect(test_rect, 4.0, 1.0, rgba(255, 255, 255, 0.09));
        r.draw_text_shadowed(
            "ТЕСТ",
            &r.styles.badge,
            test_rect,
            rgba(140, 150, 168, 0.34),
            2,
        );
    }

    row_h
}

#[allow(clippy::too_many_arguments)]
fn draw_alert_settings_drawer(
    r: &D2DRenderer,
    x: f32,
    y: f32,
    w: f32,
    s: f32,
    cue: SoundCueKind,
    rule: &AlertRuleConfig,
    hits: &mut FrameHitMap,
) -> f32 {
    let drawer_h = 88.0 * s;
    let top_margin = 2.0 * s;
    let bottom_margin = 4.0 * s;
    let card = rect(x, y + top_margin, w, drawer_h);
    let [ar, ag, ab] = rule.color;

    r.fill_round_rect(card, 5.5, rgba(8, 11, 18, 0.92));
    r.stroke_round_rect(card, 5.5, 1.0, rgba(ar, ag, ab, 0.45));
    // Left accent bar inside the drawer matching this alert's highlight color
    r.fill_round_rect(
        rect(card.left + 1.5 * s, card.top + 5.0 * s, 2.5 * s, drawer_h - 10.0 * s),
        1.25,
        rgba(ar, ag, ab, 0.92),
    );

    let pad_l = 10.0 * s;
    let pad_r = 8.0 * s;
    let inner_x = card.left + pad_l;
    let inner_w = w - pad_l - pad_r;
    let mut cy = card.top + 6.0 * s;

    // Row 1: Sound file display + [ФАЙЛ...] [ПРЕСЕТ] [СБРОС]
    let btn_gap = 4.0 * s;
    let file_w = 52.0 * s;
    let preset_w = 52.0 * s;
    let reset_w = 46.0 * s;
    let btns_total = file_w + preset_w + reset_w + btn_gap * 2.0;
    let sound_lbl_w = (inner_w - btns_total - 6.0 * s).max(60.0 * s);
    let sound_name = sound_display_name(cue, &rule.sound_path);

    r.draw_text_shadowed(
        &format!("Звук: {}", sound_name),
        &r.styles.metric_lbl,
        rect(inner_x, cy, sound_lbl_w, 19.0 * s),
        rgba(206, 218, 236, 0.96),
        0,
    );

    let btn_h = 18.0 * s;
    let mut bx = card.right - pad_r - btns_total;

    let file_btn = rect(bx, cy + 0.5 * s, file_w, btn_h);
    r.fill_round_rect(file_btn, 3.5, rgba(76, 166, 255, 0.18));
    r.stroke_round_rect(file_btn, 3.5, 1.0, rgba(76, 166, 255, 0.65));
    r.draw_text_shadowed("ФАЙЛ...", &r.styles.badge_sm, file_btn, rgba(162, 218, 255, 1.0), 2);
    hits.controls
        .push((InteractiveControl::AlertPickSoundFile(cue), file_btn));
    bx += file_w + btn_gap;

    let preset_btn = rect(bx, cy + 0.5 * s, preset_w, btn_h);
    r.fill_round_rect(preset_btn, 3.5, rgba(255, 255, 255, 0.08));
    r.stroke_round_rect(preset_btn, 3.5, 1.0, rgba(255, 255, 255, 0.22));
    r.draw_text_shadowed("ПРЕСЕТ", &r.styles.badge_sm, preset_btn, rgba(218, 228, 244, 0.96), 2);
    hits.controls
        .push((InteractiveControl::AlertCycleBuiltinSound(cue), preset_btn));
    bx += preset_w + btn_gap;

    let is_default_sound = rule.sound_path.trim().is_empty();
    let reset_btn = rect(bx, cy + 0.5 * s, reset_w, btn_h);
    r.fill_round_rect(
        reset_btn,
        3.5,
        if is_default_sound {
            rgba(255, 255, 255, 0.04)
        } else {
            rgba(255, 149, 0, 0.16)
        },
    );
    r.stroke_round_rect(
        reset_btn,
        3.5,
        1.0,
        if is_default_sound {
            rgba(255, 255, 255, 0.12)
        } else {
            rgba(255, 165, 36, 0.65)
        },
    );
    r.draw_text_shadowed(
        "СБРОС",
        &r.styles.badge_sm,
        reset_btn,
        if is_default_sound {
            rgba(148, 158, 174, 0.50)
        } else {
            rgba(255, 206, 118, 1.0)
        },
        2,
    );
    hits.controls
        .push((InteractiveControl::AlertResetSound(cue), reset_btn));

    cy += 24.0 * s;

    // Row 2: Dedicated individual volume slider (0–100%)
    draw_colored_slider_row(
        r,
        inner_x,
        cy,
        inner_w,
        s,
        "Громкость сигнала",
        &format!("{:.0}%", rule.volume * 100.0),
        rule.volume,
        rgba(ar, ag, ab, 0.94),
        0.38,
        InteractiveControl::AlertVolumeSlider(cue),
        hits,
    );

    cy += 25.0 * s;

    // Row 3: Highlight accent color selector (compact circular swatches)
    r.draw_text_shadowed(
        "Цвет подсветки:",
        &r.styles.metric_lbl,
        rect(inner_x, cy, 112.0 * s, 20.0 * s),
        rgba(196, 208, 226, 0.94),
        0,
    );

    let swatch_sz = 15.0 * s;
    let swatch_gap = 7.0 * s;
    let total_swatches_w = (ALERT_COLOR_PALETTE.len() as f32) * swatch_sz
        + ((ALERT_COLOR_PALETTE.len() - 1) as f32) * swatch_gap;
    let mut sx = card.right - pad_r - total_swatches_w;
    let sy = cy + (20.0 * s - swatch_sz) * 0.5;

    for rgb in ALERT_COLOR_PALETTE {
        let swatch = rect(sx, sy, swatch_sz, swatch_sz);
        let selected = rule.color == rgb;
        r.fill_round_rect(swatch, swatch_sz * 0.5, rgba(rgb[0], rgb[1], rgb[2], 0.96));
        if selected {
            let ring = rect(
                swatch.left - 2.0 * s,
                swatch.top - 2.0 * s,
                swatch_sz + 4.0 * s,
                swatch_sz + 4.0 * s,
            );
            r.stroke_round_rect(ring, (swatch_sz + 4.0 * s) * 0.5, 1.6, rgba(255, 255, 255, 0.98));
        } else {
            r.stroke_round_rect(swatch, swatch_sz * 0.5, 1.0, rgba(255, 255, 255, 0.24));
        }
        hits.controls
            .push((InteractiveControl::AlertPickColor(cue, rgb), swatch));
        sx += swatch_sz + swatch_gap;
    }

    drawer_h + top_margin + bottom_margin
}

fn draw_checkbox(
    r: &D2DRenderer,
    bounds: D2D_RECT_F,
    s: f32,
    label: &str,
    checked: bool,
    ctrl: InteractiveControl,
    hits: &mut FrameHitMap,
) {
    let box_sz = 13.5 * s;
    let by = bounds.top + ((bounds.bottom - bounds.top) - box_sz) * 0.5;
    let cb = rect(bounds.left, by, box_sz, box_sz);

    if checked {
        r.fill_round_rect(cb, 3.0, rgba(52, 199, 89, 0.92));
        r.draw_text_shadowed("✓", &r.styles.badge, cb, rgba(10, 20, 12, 1.0), 2);
    } else {
        r.fill_round_rect(cb, 3.0, rgba(255, 255, 255, 0.08));
        r.stroke_round_rect(cb, 3.0, 1.0, rgba(255, 255, 255, 0.28));
    }

    r.draw_text_shadowed(
        label,
        &r.styles.small,
        rect(
            bounds.left + box_sz + 6.5 * s,
            bounds.top,
            (bounds.right - bounds.left) - box_sz - 6.5 * s,
            bounds.bottom - bounds.top,
        ),
        rgba(220, 228, 240, 0.96),
        0,
    );

    hits.controls.push((ctrl, bounds));
}

fn draw_hotkey_row(
    r: &D2DRenderer,
    x: f32,
    y: f32,
    w: f32,
    s: f32,
    label: &str,
    key_text: &str,
    capturing: bool,
    ctrl: InteractiveControl,
    hits: &mut FrameHitMap,
) {
    let btn_w = 132.0 * s;
    r.draw_text_shadowed(
        label,
        &r.styles.small,
        rect(x, y, w - btn_w - 8.0 * s, 20.0 * s),
        rgba(208, 218, 234, 0.96),
        0,
    );

    let btn = rect(x + w - btn_w, y, btn_w, 20.0 * s);
    r.fill_round_rect(
        btn,
        4.0,
        if capturing {
            rgba(255, 159, 10, 0.30)
        } else {
            rgba(255, 255, 255, 0.08)
        },
    );
    r.stroke_round_rect(
        btn,
        4.0,
        1.0,
        if capturing {
            rgba(255, 159, 10, 0.92)
        } else {
            rgba(255, 255, 255, 0.22)
        },
    );
    r.draw_text_shadowed(
        key_text,
        &r.styles.badge,
        btn,
        if capturing {
            rgba(255, 214, 10, 1.0)
        } else {
            rgba(235, 242, 252, 0.98)
        },
        2,
    );
    hits.controls.push((ctrl, btn));
}
