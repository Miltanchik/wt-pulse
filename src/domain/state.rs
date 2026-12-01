use crate::domain::match_tracker::{EnemyDisplayRow, RosterCounters};
use crate::domain::stats_tracker::{MatchPersonalStats, SessionAggregateStats};
use crate::domain::tactical_advisor::TacticalSnapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectionState {
    GameOffline,
    InHangar,
    InBattle,
}

impl Default for ConnectionState {
    fn default() -> Self {
        ConnectionState::GameOffline
    }
}

impl ConnectionState {
    pub fn status_badge(&self) -> &'static str {
        match self {
            ConnectionState::GameOffline => "ОЖИДАНИЕ ИГРЫ",
            ConnectionState::InHangar => "АНГАР",
            ConnectionState::InBattle => "В БОЮ",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct OverlaySnapshot {
    pub connection: ConnectionState,
    pub match_stats: MatchPersonalStats,
    pub session_stats: SessionAggregateStats,
    pub enemies: Vec<EnemyDisplayRow>,
    pub roster_counters: RosterCounters,
    pub tactical: TacticalSnapshot,
}
