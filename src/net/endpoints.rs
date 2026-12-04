use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct HudMsgResponse {
    pub events: Vec<HudLogItem>,
    pub damage: Vec<HudLogItem>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct HudLogItem {
    pub id: u32,
    pub msg: String,
    pub sender: String,
    pub enemy: bool,
    pub mode: String,
    pub time: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct GameChatItem {
    pub id: u32,
    pub msg: String,
    pub sender: String,
    pub enemy: bool,
    pub mode: String,
    pub time: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MapInfoResponse {
    pub valid: bool,
    pub map_generation: Option<u64>,
    pub grid_size: [f64; 2],
    pub grid_steps: [f64; 2],
    pub map_min: [f64; 2],
    pub map_max: [f64; 2],
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MissionObjective {
    pub primary: bool,
    pub status: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MissionResponse {
    pub status: String,
    pub objectives: Vec<MissionObjective>,
}

impl MissionResponse {
    pub fn normalized_status(&self) -> String {
        self.status.trim().to_ascii_lowercase()
    }

    /// Returns true if `/mission.json` explicitly indicates a Test Drive / Tutorial / Training mode.
    pub fn is_explicit_test_drive_or_tutorial(&self) -> bool {
        const TEST_KEYWORDS: &[&str] = &[
            "пробный выезд",
            "пробный вылет",
            "пробный выход",
            "пробн",
            "test drive",
            "test flight",
            "test sail",
            "tutorial",
            "обучен",
            "тренировк",
            "полигон",
        ];

        self.objectives.iter().any(|obj| {
            let txt = obj.text.to_lowercase();
            TEST_KEYWORDS.iter().any(|kw| txt.contains(kw))
        })
    }

    pub fn has_real_objectives(&self) -> bool {
        !self.objectives.is_empty() && !self.is_explicit_test_drive_or_tutorial()
    }

    /// Stable mission fingerprint derived from primary/all objective texts (does not change on vehicle respawn).
    pub fn mission_fingerprint(&self) -> String {
        let mut parts: Vec<String> = self
            .objectives
            .iter()
            .filter(|o| !o.text.trim().is_empty())
            .map(|o| o.text.trim().to_lowercase())
            .collect();
        parts.sort();
        parts.dedup();
        if parts.is_empty() {
            String::new()
        } else {
            let joined = parts.join("|");
            // Compact deterministic FNV-1a hex fingerprint
            let mut h = 0xcbf29ce484222325u64;
            for b in joined.as_bytes() {
                h ^= *b as u64;
                h = h.wrapping_mul(0x100000001b3);
            }
            format!("{:016x}", h)
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct StateResponse {
    pub valid: bool,
}

fn deserialize_null_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct IndicatorsResponse {
    pub valid: bool,
    #[serde(deserialize_with = "deserialize_null_string")]
    pub army: String,
    #[serde(rename = "type", deserialize_with = "deserialize_null_string")]
    pub vehicle_type: String,
}
