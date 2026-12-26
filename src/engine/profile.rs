//! User-configurable engine settings.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::game::config::Strength;

/// Settings that require restarting the engine process: path, args, options.
pub type ProcessKey = (String, String, Vec<(String, String)>);

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct EngineProfile {
    /// Path to a UCI engine executable. Empty means "find `stockfish` on PATH".
    pub path: String,
    /// Extra command-line arguments, whitespace separated.
    pub args: String,
    /// `setoption` values sent after the handshake (e.g. Threads, Hash, WeightsFile).
    pub options: Vec<(String, String)>,
    /// Strength used for post-game analysis (local preference).
    pub analysis: Strength,
}

impl Default for EngineProfile {
    fn default() -> Self {
        EngineProfile {
            path: String::new(),
            args: String::new(),
            options: Vec::new(),
            analysis: Strength::default_analysis(),
        }
    }
}

impl EngineProfile {
    /// The configured path, or `stockfish` found on PATH (`which` handles `.exe` on Windows).
    pub fn resolve_path(&self) -> Option<PathBuf> {
        let p = self.path.trim();
        if p.is_empty() {
            which::which("stockfish").ok()
        } else {
            Some(PathBuf::from(p))
        }
    }

    /// The engine process only needs restarting if these change.
    pub fn process_key(&self) -> ProcessKey {
        (self.path.clone(), self.args.clone(), self.options.clone())
    }
}
