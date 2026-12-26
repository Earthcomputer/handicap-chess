//! Persisted user preferences (stored by eframe in the OS-appropriate config directory).

use serde::{Deserialize, Serialize};

use crate::engine::profile::EngineProfile;
use crate::game::config::GameConfig;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub name: String,
    pub host_port: u16,
    pub join_addr: String,
    pub engine: EngineProfile,
    /// Last lobby configuration used as host.
    pub last_config: GameConfig,
    /// Sound effect volume, 0.0 (muted) ..= 1.0.
    pub sound_volume: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            name: "Player".into(),
            host_port: 7878,
            join_addr: "127.0.0.1:7878".into(),
            engine: EngineProfile::default(),
            last_config: GameConfig::default(),
            sound_volume: 0.7,
        }
    }
}
