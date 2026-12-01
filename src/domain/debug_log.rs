use crate::config::AppConfig;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

/// Lightweight deduplicating debug logger running strictly on the background telemetry worker thread.
/// Logs unparsed `localhost:8111/hudmsg` strings to `%APPDATA%\WTPulse\hudmsg_unparsed_debug.log`
/// capped at 256 KB so it never bloats disk or impacts frame pacing.
pub struct UnparsedHudLogger {
    path: PathBuf,
    seen_this_session: HashSet<String>,
}

impl UnparsedHudLogger {
    pub fn new() -> Self {
        let dir = AppConfig::app_data_dir();
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("hudmsg_unparsed_debug.log");

        // Truncate if previous log grew past 256 KB
        if let Ok(meta) = fs::metadata(&path) {
            if meta.len() > 256 * 1024 {
                let _ = fs::write(&path, b"--- Log rotated (>256 KB) ---\r\n");
            }
        }

        Self {
            path,
            seen_this_session: HashSet::with_capacity(128),
        }
    }

    pub fn log_unparsed(&mut self, stream_kind: &str, id: u32, enemy_flag: bool, raw_msg: &str) {
        let trimmed = raw_msg.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.seen_this_session.len() >= 512 {
            self.seen_this_session.clear();
        }
        if !self.seen_this_session.insert(trimmed.to_string()) {
            return;
        }

        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(
                file,
                "[{} id={} enemy={}] {:?}",
                stream_kind, id, enemy_flag, trimmed
            );
        }
    }
}
