use crate::config::vehicle_db::LocalePatterns;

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
    },
    ZoneCapture {
        actor: Option<ActorUnit>,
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
    matches!(ch, '*' | '•' | '▫' | '▪')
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

    s = s.trim_start_matches(is_platform_prefix_glyph).trim_start();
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
    ];

    let mut chars = s.char_indices();
    let Some((_, first_ch)) = chars.next() else {
        return s;
    };

    // 1. Paired bracket squadron tags: e.g. `[CLAN] Nick`, `[MY CLAN] Nick`, `〘TAG〙Nick`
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

    // 2. Symmetric delimiter squadron tags: e.g. `=EREST= Miltunya`, `=EREST=Miltunya`, `-TAG- Nick`, `^TAG^ Nick`
    if !first_ch.is_alphanumeric() && !first_ch.is_whitespace() {
        for (idx, ch) in chars {
            if ch == first_ch {
                let inner = &s[first_ch.len_utf8()..idx];
                let inner_len = inner.chars().count();
                let after = s[idx + ch.len_utf8()..].trim_start();
                if (1..=10).contains(&inner_len)
                    && !inner.contains(' ')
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
        if (3..=12).contains(&t_chars.len())
            && !t_chars[0].is_alphanumeric()
            && !t_chars[t_chars.len() - 1].is_alphanumeric()
            && rest.chars().count() >= 2
        {
            return rest;
        }
    }

    s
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

    // Clean display name (keep clan tag if user wants, or clean PUA glyphs)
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

/// Extracts leading `<Actor (Vehicle)>` from the start of a string like `"Miltunya (F-16C) сбит ПВО"`.
fn extract_leading_actor_unit(clean: &str) -> Option<(ActorUnit, &str)> {
    // Try every `)` position from left to right where balanced parens close back to depth 0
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
                            return Some((actor, remainder));
                        }
                        seen_open = false;
                    }
                }
            }
            _ => {}
        }
    }
    None
}

pub fn parse_hud_message(
    msg: &str,
    api_enemy_flag: bool,
    locale: &LocalePatterns,
) -> Option<CombatEvent> {
    let clean = sanitize_hud_text(msg);
    if clean.is_empty() {
        return None;
    }
    let clean_lc = clean.to_lowercase();

    // 1. Two-party Kill events: `<Attacker (Veh)> <kill_verb> <Victim (Veh)>`
    for verb in &locale.kill_verbs {
        let pattern = format!(") {} ", verb.to_lowercase());
        if let Some(split_pos) = clean_lc.find(&pattern) {
            let left = &clean[..split_pos + 1];
            let right = &clean[split_pos + pattern.len()..];
            if let (Some(attacker), Some(victim)) =
                (extract_actor_unit(left), extract_actor_unit(right))
            {
                return Some(CombatEvent::Kill {
                    attacker,
                    victim,
                    api_enemy_flag,
                });
            }
        }
    }

    // 2. Two-party Crit / Severe Damage / Fire events (Assist tracking + Enemy Vehicle Spotting)
    for verb in &locale.damage_assist_verbs {
        let pattern = format!(") {} ", verb.to_lowercase());
        if let Some(split_pos) = clean_lc.find(&pattern) {
            let left = &clean[..split_pos + 1];
            let right = &clean[split_pos + pattern.len()..];
            if let (Some(attacker), Some(victim)) =
                (extract_actor_unit(left), extract_actor_unit(right))
            {
                return Some(CombatEvent::CriticalOrFire {
                    attacker,
                    victim,
                    api_enemy_flag,
                });
            }
        }
    }

    // 3. Explicit Direct Assist messages if emitted in `hudmsg`
    for kw in &locale.direct_assist_keywords {
        let kw_lc = kw.to_lowercase();
        if let Some(pos) = clean_lc.find(&kw_lc) {
            let left = clean[..pos].trim();
            let right = clean[pos + kw.len()..].trim();
            let assistant = extract_actor_unit(left);
            let victim = extract_actor_unit(right);
            return Some(CombatEvent::DirectAssist {
                involves_local_player_hint: assistant.is_none(),
                assistant,
                victim,
            });
        }
    }

    // 4. Single-party Crash / Bail-Out / Wrecked / Drowned / AI-Killed events
    for suffix in &locale.self_death_suffixes {
        let pat = format!(") {}", suffix.to_lowercase());
        if clean_lc.ends_with(&pat) {
            let cut_len = clean.len().saturating_sub(suffix.len() + 1);
            if let Some(victim) = extract_actor_unit(&clean[..cut_len]) {
                return Some(CombatEvent::SelfDeath {
                    victim,
                    api_enemy_flag,
                });
            }
        }
    }

    // 5. Passive AI / Environment kill: `<Victim (Veh)> сбит ПВО ...` / `<Victim (Veh)> has been destroyed by ...`
    if let Some((victim, remainder)) = extract_leading_actor_unit(&clean) {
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
                victim,
                api_enemy_flag,
            });
        }
    }

    // 6. Zone Capture events
    for cap_kw in &locale.capture_keywords {
        let kw_lc = cap_kw.to_lowercase();
        if let Some(pos) = clean_lc.find(&kw_lc) {
            let left = clean[..pos].trim();
            let actor = extract_actor_unit(left);
            return Some(CombatEvent::ZoneCapture {
                actor,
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

        // Attached clan tag with no space + nested parens
        assert_eq!(normalize_player_identity("=EREST=Miltunya"), "miltunya");
        assert_eq!(normalize_player_identity("[MY CLAN] Miltunya"), "miltunya");
        assert_eq!(normalize_player_identity("^TAG^ Miltunya (T-80BVM)"), "miltunya");
    }

    #[test]
    fn parses_bail_out_and_ai_deaths() {
        let locale = LocalePatterns::default();

        let bail = "=EREST= Miltunya (Су-25СМ3) покинул самолёт.";
        let ev = parse_hud_message(bail, false, &locale).expect("must parse bail out");
        assert!(matches!(ev, CombatEvent::SelfDeath { .. }));

        let en_bail = "Pilot_1 (F-16C) has bailed out";
        let ev2 = parse_hud_message(en_bail, false, &locale).expect("must parse EN bail out");
        assert!(matches!(ev2, CombatEvent::SelfDeath { .. }));

        let ai_kill = "Miltunya (Ka-52) сбит ПВО";
        let ev3 = parse_hud_message(ai_kill, false, &locale).expect("must parse AI AAA death");
        assert!(matches!(ev3, CombatEvent::SelfDeath { .. }));
    }
}
