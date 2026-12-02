use crate::net::endpoints::{
    GameChatItem, HudMsgResponse, IndicatorsResponse, MapInfoResponse, MissionResponse,
    StateResponse,
};
use std::io::Read;
use std::time::Duration;

const BASE_URL: &str = "http://127.0.0.1:8111";

pub struct WtHttpClient {
    agent: ureq::Agent,
    read_buf: Vec<u8>,
}

impl WtHttpClient {
    pub fn new() -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_millis(250))
            .timeout_read(Duration::from_millis(350))
            .timeout_write(Duration::from_millis(200))
            .max_idle_connections(4)
            .max_idle_connections_per_host(4)
            .build();

        Self {
            agent,
            read_buf: Vec::with_capacity(32 * 1024),
        }
    }

    fn get_json<T: serde::de::DeserializeOwned>(&mut self, path: &str) -> Result<T, ()> {
        let url = format!("{}{}", BASE_URL, path);
        let resp = self
            .agent
            .get(&url)
            .set("Connection", "keep-alive")
            .call()
            .map_err(|_| ())?;

        self.read_buf.clear();
        // Long sessions can return >512 KB on `/hudmsg?lastEvt=0&lastDmg=0` dumps; allow up to 8 MB
        resp.into_reader()
            .take(8 * 1024 * 1024)
            .read_to_end(&mut self.read_buf)
            .map_err(|_| ())?;

        serde_json::from_slice::<T>(&self.read_buf).map_err(|_| ())
    }

    pub fn fetch_map_info(&mut self) -> Result<MapInfoResponse, ()> {
        self.get_json("/map_info.json")
    }

    pub fn fetch_mission(&mut self) -> Result<MissionResponse, ()> {
        self.get_json("/mission.json")
    }

    pub fn fetch_state(&mut self) -> Result<StateResponse, ()> {
        self.get_json("/state")
    }

    pub fn fetch_indicators(&mut self) -> Result<IndicatorsResponse, ()> {
        self.get_json("/indicators")
    }

    pub fn fetch_hudmsg(&mut self, last_evt: u32, last_dmg: u32) -> Result<HudMsgResponse, ()> {
        let path = format!("/hudmsg?lastEvt={}&lastDmg={}", last_evt, last_dmg);
        self.get_json(&path)
    }

    pub fn fetch_gamechat(&mut self, last_id: u32) -> Result<Vec<GameChatItem>, ()> {
        let path = format!("/gamechat?lastId={}", last_id);
        self.get_json(&path)
    }
}
