use crate::config::vehicle_db::{LocalePatterns, VehicleDomainHint};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorUnit {
    /// Clean display name without Bidi/PUA garbage, e.g. "=EREST= Miltunya" or "Miltunya"
    pub display_name: String,
    /// Clean nickname without clan tag for compact HUD display, e.g. "Miltunya"
    pub short_name: String,
    /// Normalized lowercase identity without clan tag or console markers (`*`, `@psn`, `@live`)
    pub canonical_key: String,
    /// Clean vehicle label extracted from balanced trailing parentheses
    pub vehicle: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CombatEvent {
    Kill {
        attacker: ActorUnit,
        victim: ActorUnit,
        api_enemy_flag: bool,
        victim_domain_hint: Option<VehicleDomainHint>,
    },
    CriticalOrFire {
        attacker: ActorUnit,
        victim: ActorUnit,
        api_enemy_flag: bool,
    },
    DirectAssist {
        assistant: Option<ActorUnit>,
        victim: Option<ActorUnit>,
        involves_local_player_hint: bool,
    },
    SelfDeath {
        victim: ActorUnit,
        api_enemy_flag: bool,
        victim_domain_hint: Option<VehicleDomainHint>,
    },
    ZoneCapture {
        actor: Option<ActorUnit>,
        api_enemy_flag: bool,
    },
    /// Player confirmed alive in a specific vehicle (awards, first/final strike, AI/missile kill).
    /// Used for live enemy vehicle spotting, SPAA/CAS alerts, and Tab un-elimination without counting as PvP kill.
    PlayerSpottedAlive {
        actor: ActorUnit,
        api_enemy_flag: bool,
    },
    /// Player disconnected / left the battle (`потерял связь`, `has disconnected`, `lost connection`).
    PlayerDisconnected {
        display_name: String,
        short_name: String,
        canonical_key: String,
        api_enemy_flag: bool,
    },
}

/// Strips Unicode Directional Isolates (`\u{2068}` FSI, `\u{2069}` PDI), zero-width marks,
/// and normalizes tabs / NBSP (`\u{00A0}`) / multiple spaces into single ASCII spaces.
pub fn sanitize_hud_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true; // trims leading spaces automatically

    for ch in raw.chars() {
        if is_bidi_or_format_char(ch) {
            continue;
        }
        if ch.is_whitespace() || ch == '\u{00A0}' || ch == '\u{202F}' || ch == '\u{3000}' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[inline]
fn is_bidi_or_format_char(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x00AD
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
    )
}

#[inline]
fn is_platform_prefix_glyph(ch: char) -> bool {
    let code = ch as u32;
    matches!(ch, '*' | '•' | '▫' | '▪' | '⋇')
        || matches!(
            code,
            0x2417 | 0x2419 | 0x2420 | 0x2580..=0x2588 | 0xE000..=0xF8FF
        )
}

/// Strips clan tags, platform glyphs, and `@psn`/`@live` while preserving original letter case.
pub fn extract_clean_short_nick(raw: &str) -> String {
    let cleaned = sanitize_hud_text(raw);
    let mut s = cleaned.as_str().trim();

    // If user accidentally included `(Vehicle)` in nickname box, strip trailing paren group
    if s.ends_with(')') {
        if let Some(open_idx) = find_matching_open_paren(s) {
            let before = s[..open_idx].trim();
            if !before.is_empty() {
                s = before;
            }
        }
    }

    // Strip clan tag BEFORE stripping `*`/`•`/`⋇` platform markers so `*8a* Nick` squadron tags aren't broken!
    s = strip_leading_clan_tag(s);
    s = s.trim_start_matches(is_platform_prefix_glyph).trim_start();
    // Run once more in case a platform icon preceded a clan tag (e.g. `\u{F055}[CLAN] Nick`)
    s = strip_leading_clan_tag(s);
    s = s.trim_start_matches(is_platform_prefix_glyph).trim_start();

    if let Some(at_idx) = s.rfind('@') {
        let suffix = &s[at_idx + 1..];
        if matches!(
            suffix.to_ascii_lowercase().as_str(),
            "psn" | "live" | "xbox" | "steam" | "epic" | "dmm"
        ) {
            s = s[..at_idx].trim_end();
        }
    }

    s.trim().to_string()
}

/// Normalizes a player's nickname to lowercase canonical identity (`=EREST= \u{2068}Miltunya\u{2069}` -> `"miltunya"`).
pub fn normalize_player_identity(raw: &str) -> String {
    extract_clean_short_nick(raw).to_lowercase()
}

fn strip_leading_clan_tag(s: &str) -> &str {
    const PAIRED_BRACKETS: &[(char, char)] = &[
        ('[', ']'),
        ('(', ')'),
        ('{', '}'),
        ('<', '>'),
        ('〘', '〙'),
        ('【', '】'),
        ('『', '』'),
        ('「', '」'),
        ('《', '》'),
        ('〈', '〉'),
        ('〔', '〕'),
        ('«', '»'),
        ('‹', '›'),
        ('┢', '┪'),
        ('⋠', '⋡'),
        ('┾', '┿'),
        ('╊', '╋'),
        ('┠', '┨'),
        ('┣', '┫'),
        ('┡', '┩'),
        ('┟', '┧'),
        ('┝', '┥'),
        ('├', '┤'),
        ('╟', '╢'),
        ('╠', '╣'),
        ('╖', '╖'),
    ];

    let mut chars = s.char_indices();
    let Some((_, first_ch)) = chars.next() else {
        return s;
    };

    // 1. Paired bracket squadron tags: e.g. `[CLAN] Nick`, `[MY CLAN] Nick`, `〘TAG〙Nick`, `┾GuPWT┿ Nick`
    for &(open_b, close_b) in PAIRED_BRACKETS {
        if first_ch == open_b {
            for (idx, ch) in chars.clone() {
                if ch == close_b {
                    let inner_chars = s[first_ch.len_utf8()..idx].chars().count();
                    let after = s[idx + ch.len_utf8()..].trim_start();
                    if (1..=14).contains(&inner_chars) && after.chars().count() >= 2 {
                        return after;
                    }
                    break;
                }
            }
        }
    }

    // 2. Symmetric delimiter squadron tags: e.g. `=EREST= Miltunya`, `=EREST=Miltunya`, `*8a* Nick`, `-TAG- Nick`, `^TAG^ Nick`
    // Exclude `_` (standard nickname char) and require whitespace after closing delimiter except for `=`
    // so nicknames like `-_-Shadow-_-` are never mangled.
    if !first_ch.is_alphanumeric() && !first_ch.is_whitespace() && first_ch != '_' {
        for (idx, ch) in chars {
            if ch == first_ch {
                let inner = &s[first_ch.len_utf8()..idx];
                let inner_len = inner.chars().count();
                let raw_after = &s[idx + ch.len_utf8()..];
                let has_sep_space = raw_after.starts_with(char::is_whitespace);
                let after = raw_after.trim_start();
                if (1..=10).contains(&inner_len)
                    && !inner.contains(' ')
                    && (has_sep_space || first_ch == '=')
                    && after.chars().count() >= 2
                {
                    return after;
                }
                break;
            }
            if ch.is_whitespace() {
                break;
            }
        }
    }

    // 3. Space-separated non-alphanumeric wrapped token fallback (e.g. `\TAG/ Nick`)
    if let Some(space_idx) = s.find(' ') {
        let token = &s[..space_idx];
        let rest = s[space_idx + 1..].trim_start();
        let t_chars: Vec<char> = token.chars().collect();
        if (3..=14).contains(&t_chars.len())
            && !t_chars[0].is_alphanumeric()
            && t_chars[0] != '_'
            && !t_chars[t_chars.len() - 1].is_alphanumeric()
            && t_chars[t_chars.len() - 1] != '_'
            && rest.chars().count() >= 2
        {
            return rest;
        }
    }

    s
}

/// Byte-safe case-insensitive substring search returning exact `(start_byte, end_byte)` in `haystack`.
/// Never panics or mis-slices even when Unicode lowercase expands byte length (e.g., Turkish `İ`).
fn find_ci_span(haystack: &str, needle_lc: &str) -> Option<(usize, usize)> {
    if needle_lc.is_empty() {
        return Some((0, 0));
    }

    // Build lowercased string alongside original byte boundaries for every emitted lowercased char.
    let mut lc = String::with_capacity(haystack.len());
    let mut orig_start_for_lc_byte: Vec<usize> = Vec::with_capacity(haystack.len());
    let mut orig_end_for_lc_byte: Vec<usize> = Vec::with_capacity(haystack.len());

    for (orig_idx, ch) in haystack.char_indices() {
        let orig_end = orig_idx + ch.len_utf8();
        for lch in ch.to_lowercase() {
            let l_len = lch.len_utf8();
            lc.push(lch);
            for _ in 0..l_len {
                orig_start_for_lc_byte.push(orig_idx);
                orig_end_for_lc_byte.push(orig_end);
            }
        }
    }

    let pos = lc.find(needle_lc)?;
    let end_pos = pos + needle_lc.len();
    let orig_start = *orig_start_for_lc_byte.get(pos)?;
    let orig_end = *orig_end_for_lc_byte.get(end_pos.checked_sub(1)?)?;
    Some((orig_start, orig_end))
}

/// Byte-safe case-insensitive suffix check returning the exact prefix slice of `haystack`.
fn strip_suffix_ci<'a>(haystack: &'a str, suffix_lc: &str) -> Option<&'a str> {
    if suffix_lc.is_empty() {
        return Some(haystack);
    }
    let mut lc = String::with_capacity(haystack.len());
    let mut orig_start_for_lc_byte: Vec<usize> = Vec::with_capacity(haystack.len());

    for (orig_idx, ch) in haystack.char_indices() {
        for lch in ch.to_lowercase() {
            let l_len = lch.len_utf8();
            lc.push(lch);
            for _ in 0..l_len {
                orig_start_for_lc_byte.push(orig_idx);
            }
        }
    }

    if !lc.ends_with(suffix_lc) {
        return None;
    }
    let lc_cut = lc.len() - suffix_lc.len();
    let orig_cut = if lc_cut == lc.len() {
        haystack.len()
    } else {
        *orig_start_for_lc_byte.get(lc_cut)?
    };
    Some(&haystack[..orig_cut])
}

fn find_matching_open_paren(trimmed: &str) -> Option<usize> {
    let mut depth = 0i32;
    for (idx, ch) in trimmed.char_indices().rev() {
        match ch {
            ')' => depth += 1,
            '(' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

/// Extracts `Player Name (Vehicle (Subvariant))` from the end of `segment`.
pub fn extract_actor_unit(segment: &str) -> Option<ActorUnit> {
    let cleaned = sanitize_hud_text(segment);
    let trimmed = cleaned.trim().trim_end_matches('.');
    if !trimmed.ends_with(')') {
        return None;
    }

    let open_idx = find_matching_open_paren(trimmed)?;
    let raw_name_part = trimmed[..open_idx].trim();
    let vehicle_part = trimmed[open_idx + 1..trimmed.len() - 1].trim();

    if raw_name_part.is_empty() || vehicle_part.is_empty() {
        return None;
    }

    let short_name = extract_clean_short_nick(raw_name_part);
    let canonical_key = short_name.to_lowercase();
    if canonical_key.is_empty() {
        return None;
    }

    let clean_display = raw_name_part
        .trim_start_matches(is_platform_prefix_glyph)
        .trim()
        .to_string();

    Some(ActorUnit {
        display_name: if clean_display.is_empty() {
            short_name.clone()
        } else {
            clean_display
        },
        short_name,
        canonical_key,
        vehicle: vehicle_part.to_string(),
    })
}

/// Yields every balanced leading `<Actor (Vehicle)>` candidate (handles nicknames containing parentheses
/// like `"Nick (1) (T-80BVM) сбит ПВО"`).
fn extract_leading_actor_candidates(clean: &str) -> Vec<(ActorUnit, &str)> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut seen_open = false;
    for (idx, ch) in clean.char_indices() {
        match ch {
            '(' => {
                depth += 1;
                seen_open = true;
            }
            ')' => {
                if seen_open {
                    depth -= 1;
                    if depth == 0 {
                        let candidate = &clean[..=idx];
                        let remainder = clean[idx + 1..].trim_start();
                        if let Some(actor) = extract_actor_unit(candidate) {
                            out.push((actor, remainder));
                        }
                        seen_open = false;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn infer_domain_hint_from_kill_verb(verb_lc: &str) -> Option<VehicleDomainHint> {
    if verb_lc.contains("сбил") || verb_lc.contains("shot down") {
        Some(VehicleDomainHint::Air)
    } else if verb_lc.contains("потопил") || verb_lc.contains("sunk") {
        Some(VehicleDomainHint::Naval)
    } else {
        None
    }
}

fn infer_domain_hint_from_death_text(text_lc: &str) -> Option<VehicleDomainHint> {
    if text_lc.contains("самолёт")
        || text_lc.contains("самолет")
        || text_lc.contains("вертолёт")
        || text_lc.contains("вертолет")
        || text_lc.contains("разбился")
        || text_lc.contains("сбит")
        || text_lc.contains("aircraft")
        || text_lc.contains("helicopter")
        || text_lc.contains("crashed")
        || text_lc.contains("shot down")
    {
        Some(VehicleDomainHint::Air)
    } else if text_lc.contains("корабль")
        || text_lc.contains("затонул")
        || text_lc.contains("потоплен")
        || text_lc.contains("ship")
        || text_lc.contains("sunk")
    {
        Some(VehicleDomainHint::Naval)
    } else if text_lc.contains("танк") || text_lc.contains("tank") {
        Some(VehicleDomainHint::Ground)
    } else {
        None
    }
}

pub fn is_known_ignored_hud_message(msg: &str) -> bool {
    msg.contains("NET_PLAYER_DISCONNECT_FROM_GAME")
}

pub fn parse_hud_message(
    msg: &str,
    api_enemy_flag: bool,
    locale: &LocalePatterns,
) -> Option<CombatEvent> {
    let clean = sanitize_hud_text(msg);
    if clean.is_empty() || is_known_ignored_hud_message(&clean) {
        return None;
    }

    // 1a. Pass 1 — Two-party Kill events: `<Attacker (Veh)> <kill_verb> <Victim (Veh)>`
    //     Run across ALL kill_verbs before checking plain AI kills so a player nick containing
    //     another verb can never hijack a real two-party kill!
    for verb in &locale.kill_verbs {
        let verb_lc = verb.to_lowercase();
        let pattern_with_paren = format!(") {} ", verb_lc);
        if let Some((start, end)) = find_ci_span(&clean, &pattern_with_paren) {
            let left = &clean[..start + 1];
            let right = &clean[end..];
            if let Some(attacker) = extract_actor_unit(left) {
                if let Some(victim) = extract_actor_unit(right) {
                    return Some(CombatEvent::Kill {
                        attacker,
                        victim,
                        api_enemy_flag,
                        victim_domain_hint: infer_domain_hint_from_kill_verb(&verb_lc),
                    });
                }
                // Attacker destroyed an AI unit, drone, or missile -> spots attacker alive in vehicle!
                return Some(CombatEvent::PlayerSpottedAlive {
                    actor: attacker,
                    api_enemy_flag,
                });
            }
        }
    }

    // 1b. Pass 2 — Active-voice AI/AAA/Artillery kills without `(Vehicle)` on the attacker side
    for verb in &locale.kill_verbs {
        let verb_lc = verb.to_lowercase();
        let pattern_plain = format!(" {} ", verb_lc);
        if let Some((start, end)) = find_ci_span(&clean, &pattern_plain) {
            let left = clean[..start].trim();
            let right = clean[end..].trim();
            if !left.is_empty() && !left.ends_with(')') {
                if let Some(victim) = extract_actor_unit(right) {
                    return Some(CombatEvent::SelfDeath {
                        victim,
                        api_enemy_flag,
                        victim_domain_hint: infer_domain_hint_from_kill_verb(&verb_lc),
                    });
                }
            }
        }
    }

    // 2. Two-party Crit / Severe Damage / Fire events (Assist tracking + Enemy Vehicle Spotting)
    for verb in &locale.damage_assist_verbs {
        let pattern = format!(") {} ", verb.to_lowercase());
        if let Some((start, end)) = find_ci_span(&clean, &pattern) {
            let left = &clean[..start + 1];
            let right = &clean[end..];
            if let Some(attacker) = extract_actor_unit(left) {
                if let Some(victim) = extract_actor_unit(right) {
                    return Some(CombatEvent::CriticalOrFire {
                        attacker,
                        victim,
                        api_enemy_flag,
                    });
                }
                return Some(CombatEvent::PlayerSpottedAlive {
                    actor: attacker,
                    api_enemy_flag,
                });
            }
        }
    }

    // 3. Explicit Direct Assist messages if emitted in `hudmsg`
    for kw in &locale.direct_assist_keywords {
        let kw_lc = kw.to_lowercase();
        if let Some((start, end)) = find_ci_span(&clean, &kw_lc) {
            let left = clean[..start].trim();
            let right = clean[end..].trim();
            let assistant = extract_actor_unit(left);
            let victim = extract_actor_unit(right);
            return Some(CombatEvent::DirectAssist {
                // Only infer local player when no subject precedes the assist keyword
                // (prevents attributing another player's un-parenthesized assist to local player!)
                involves_local_player_hint: assistant.is_none() && left.is_empty(),
                assistant,
                victim,
            });
        }
    }

    // 4. Single-party Crash / Bail-Out / Wrecked / Drowned / Burned Down / AI-Killed events
    for suffix in &locale.self_death_suffixes {
        let suffix_lc = suffix.to_lowercase();
        let pat = format!(") {}", suffix_lc);
        if let Some(prefix) = strip_suffix_ci(&clean, &pat) {
            let actor_slice = &clean[..prefix.len() + 1];
            if let Some(victim) = extract_actor_unit(actor_slice) {
                return Some(CombatEvent::SelfDeath {
                    victim,
                    api_enemy_flag,
                    victim_domain_hint: infer_domain_hint_from_death_text(&suffix_lc),
                });
            }
        }
    }

    // 5. Passive AI / Environment kill: `<Victim (Veh)> сбит ПВО ...` / `<Victim (Veh)> был уничтожен ...`
    let candidates = extract_leading_actor_candidates(&clean);
    for (victim, remainder) in &candidates {
        let rem_lc = remainder.trim_end_matches('.').to_lowercase();
        if locale
            .ai_killed_prefixes
            .iter()
            .any(|p| rem_lc.starts_with(&p.to_lowercase()))
            || locale
                .self_death_suffixes
                .iter()
                .any(|s| rem_lc == s.trim_end_matches('.').to_lowercase())
        {
            return Some(CombatEvent::SelfDeath {
                victim: victim.clone(),
                api_enemy_flag,
                victim_domain_hint: infer_domain_hint_from_death_text(&rem_lc),
            });
        }
    }

    // 6. Zone Capture events
    for cap_kw in &locale.capture_keywords {
        let kw_lc = cap_kw.to_lowercase();
        if let Some((start, _)) = find_ci_span(&clean, &kw_lc) {
            let left = clean[..start].trim();
            let actor = extract_actor_unit(left);
            return Some(CombatEvent::ZoneCapture {
                actor,
                api_enemy_flag,
            });
        }
    }

    // 7. Player Disconnected / Left Match (`[MRCLS] Gashran потерял связь`, `Player has disconnected`)
    let clean_no_dot = clean.trim_end_matches('.');
    for disc in &locale.disconnect_suffixes {
        let pat = format!(" {}", disc.to_lowercase());
        if let Some(raw_player) = strip_suffix_ci(clean_no_dot, &pat) {
            let trimmed = raw_player.trim();
            if !trimmed.is_empty() {
                let short_name = extract_clean_short_nick(trimmed);
                let canonical_key = short_name.to_lowercase();
                if !canonical_key.is_empty() {
                    let display_name = trimmed
                        .trim_start_matches(is_platform_prefix_glyph)
                        .trim()
                        .to_string();
                    return Some(CombatEvent::PlayerDisconnected {
                        display_name: if display_name.is_empty() {
                            short_name.clone()
                        } else {
                            display_name
                        },
                        short_name,
                        canonical_key,
                        api_enemy_flag,
                    });
                }
            }
        }
    }

    // 8. Awards / First Strike / Final Blow -> live vehicle sighting (`PlayerSpottedAlive`)
    for (actor, remainder) in &candidates {
        let rem_lc = remainder.to_lowercase();
        if locale
            .award_verbs
            .iter()
            .any(|v| rem_lc.starts_with(&v.to_lowercase()))
        {
            return Some(CombatEvent::PlayerSpottedAlive {
                actor: actor.clone(),
                api_enemy_flag,
            });
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_bidi_isolates_tabs_and_diverse_clan_tags() {
        let locale = LocalePatterns::default();

        // Exact real-world Dagor FSI/PDI (\u{2068}..\u{2069}) + =EREST= squadron + tabs!
        let msg = "=EREST=\u{00A0}\u{2068}Miltunya\u{2069}\t(\u{2068}Т-80БВМ\u{2069})\tуничтожил\t〘CLAN〙\u{2068}\u{F055}EnemyAce@psn\u{2069} (Панцирь-С1)";
        let ev = parse_hud_message(msg, false, &locale).expect("must parse bidi + tabs");
        match ev {
            CombatEvent::Kill {
                attacker, victim, ..
            } => {
                assert_eq!(attacker.canonical_key, "miltunya");
                assert_eq!(attacker.short_name, "Miltunya");
                assert_eq!(attacker.vehicle, "Т-80БВМ");
                assert_eq!(victim.canonical_key, "enemyace");
                assert_eq!(victim.vehicle, "Панцирь-С1");
            }
            _ => panic!("expected Kill"),
        }

        // Attached clan tag with no space, box-drawing clan tags, underscore nicknames
        assert_eq!(normalize_player_identity("=EREST=Miltunya"), "miltunya");
        assert_eq!(normalize_player_identity("[MY CLAN] Miltunya"), "miltunya");
        assert_eq!(normalize_player_identity("^TAG^ Miltunya (T-80BVM)"), "miltunya");
        assert_eq!(
            normalize_player_identity("┾GuPWT┿ DigitalerPixel"),
            "digitalerpixel"
        );
        assert_eq!(normalize_player_identity("╊CSAF╋ NyksS_"), "nykss_");
        assert_eq!(
            normalize_player_identity("=TRgK= ⋇Fenrisulfr38110"),
            "fenrisulfr38110"
        );
        // Underscore-wrapped & punctuation-wrapped nicknames must NOT be corrupted by clan-tag stripping;
        // `*8a* Nick` squadron tags MUST be stripped cleanly before `*` platform prefix removal!
        assert_eq!(normalize_player_identity("_Shadow_99"), "_shadow_99");
        assert_eq!(normalize_player_identity("[CLAN] _Shadow_99"), "_shadow_99");
        assert_eq!(
            normalize_player_identity("*8a* voidwalkerxviivi"),
            "voidwalkerxviivi"
        );
        assert_eq!(normalize_player_identity("-_-Shadow-_-"), "-_-shadow-_-");
        assert_eq!(
            normalize_player_identity("[CLAN] -_-Shadow-_-"),
            "-_-shadow-_-"
        );

        // `сбил` / `shot down` MUST attach `Some(VehicleDomainHint::Air)`
        let air_kill = parse_hud_message(
            "Miltunya (Панцирь-С1) сбил EnemyPilot (AD-4)",
            false,
            &locale,
        )
        .expect("must parse air kill");
        assert!(matches!(
            air_kill,
            CombatEvent::Kill {
                victim_domain_hint: Some(VehicleDomainHint::Air),
                ..
            }
        ));
    }

    #[test]
    fn parses_bail_out_burned_ai_disconnect_awards_and_unicode_case_safety() {
        let locale = LocalePatterns::default();

        let bail = "=EREST= Miltunya (Су-25СМ3) покинул самолёт.";
        assert!(matches!(
            parse_hud_message(bail, false, &locale),
            Some(CombatEvent::SelfDeath { .. })
        ));

        let burned = "=EREST= Miltunya (Т-80БВМ) сгорел.";
        assert!(matches!(
            parse_hud_message(burned, false, &locale),
            Some(CombatEvent::SelfDeath { .. })
        ));

        let active_ai = "ПВО сбило Miltunya (Су-25СМ3)";
        match parse_hud_message(active_ai, false, &locale).expect("must parse active AI kill") {
            CombatEvent::SelfDeath { victim, .. } => {
                assert_eq!(victim.canonical_key, "miltunya");
                assert_eq!(victim.vehicle, "Су-25СМ3");
            }
            other => panic!("expected SelfDeath, got {:?}", other),
        }

        let passive_ai_parens = "Nick (1) (T-80BVM) был уничтожен артиллерией";
        match parse_hud_message(passive_ai_parens, false, &locale)
            .expect("must parse parens in nick + passive AI")
        {
            CombatEvent::SelfDeath { victim, .. } => {
                assert_eq!(victim.vehicle, "T-80BVM");
            }
            other => panic!("expected SelfDeath, got {:?}", other),
        }

        let disc = "[MRCLS] Gashran потерял связь";
        match parse_hud_message(disc, false, &locale).expect("must parse disconnect") {
            CombatEvent::PlayerDisconnected { canonical_key, .. } => {
                assert_eq!(canonical_key, "gashran");
            }
            other => panic!("expected PlayerDisconnected, got {:?}", other),
        }

        let award = "┾GuPWT┿ DigitalerPixel (Ми-28НМ) получил \"Удар из тени: x3!\"";
        match parse_hud_message(award, false, &locale).expect("must parse award spotting") {
            CombatEvent::PlayerSpottedAlive { actor, .. } => {
                assert_eq!(actor.canonical_key, "digitalerpixel");
                assert_eq!(actor.vehicle, "Ми-28НМ");
            }
            other => panic!("expected PlayerSpottedAlive, got {:?}", other),
        }

        // Turkish capital İ changes UTF-8 byte length on `.to_lowercase()` — MUST NOT panic!
        let turkish = "İstanbul_Ace (F-16C) уничтожил Enemy2 (Т-90М)";
        match parse_hud_message(turkish, false, &locale).expect("must handle Unicode byte length change") {
            CombatEvent::Kill {
                attacker, victim, ..
            } => {
                assert_eq!(attacker.vehicle, "F-16C");
                assert_eq!(victim.canonical_key, "enemy2");
            }
            other => panic!("expected Kill, got {:?}", other),
        }
    }
}
