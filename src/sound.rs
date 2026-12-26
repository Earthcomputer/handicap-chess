//! Sound effects. The clips are WAV files under `assets/sounds/`, embedded at compile time,
//! so they can be swapped without touching the code.

use std::io::Cursor;

use rodio::buffer::SamplesBuffer;
use rodio::{
    ChannelCount, Decoder, DeviceSinkBuilder, MixerDeviceSink, Sample, SampleRate, Source,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sfx {
    Move,
    Capture,
    Castle,
    GameStart,
    GameEnd,
    Hint,
}

const ALL: [Sfx; 6] = [
    Sfx::Move,
    Sfx::Capture,
    Sfx::Castle,
    Sfx::GameStart,
    Sfx::GameEnd,
    Sfx::Hint,
];

impl Sfx {
    fn wav(self) -> &'static [u8] {
        match self {
            Sfx::Move => include_bytes!("../assets/sounds/move.wav"),
            Sfx::Capture => include_bytes!("../assets/sounds/capture.wav"),
            Sfx::Castle => include_bytes!("../assets/sounds/castle.wav"),
            Sfx::GameStart => include_bytes!("../assets/sounds/game_start.wav"),
            Sfx::GameEnd => include_bytes!("../assets/sounds/game_end.wav"),
            Sfx::Hint => include_bytes!("../assets/sounds/hint.wav"),
        }
    }
}

/// A decoded clip, ready to hand to the mixer.
struct Clip {
    channels: ChannelCount,
    rate: SampleRate,
    samples: Vec<Sample>,
}

fn decode(wav: &'static [u8]) -> Result<Clip, String> {
    let decoder = Decoder::new_wav(Cursor::new(wav)).map_err(|e| e.to_string())?;
    Ok(Clip {
        channels: decoder.channels(),
        rate: decoder.sample_rate(),
        samples: decoder.collect(),
    })
}

pub struct Sound {
    /// `None` if no audio device could be opened; sounds are then silently skipped.
    sink: Option<MixerDeviceSink>,
    /// Indexed by `Sfx as usize`; `None` if that file failed to decode.
    clips: Vec<Option<Clip>>,
    /// 0.0 (muted) ..= 1.0
    pub volume: f32,
}

impl Sound {
    pub fn new() -> Self {
        let sink = DeviceSinkBuilder::open_default_sink()
            .map(|mut s| {
                s.log_on_drop(false);
                s
            })
            .ok();
        Sound {
            sink,
            clips: ALL.iter().map(|s| decode(s.wav()).ok()).collect(),
            volume: 0.7,
        }
    }

    pub fn play(&self, sfx: Sfx) {
        let (Some(sink), Some(clip)) = (&self.sink, &self.clips[sfx as usize]) else {
            return;
        };
        if self.volume <= 0.0 {
            return;
        }
        let source =
            SamplesBuffer::new(clip.channels, clip.rate, clip.samples.clone()).amplify(self.volume);
        sink.mixer().add(source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_clips_decode() {
        for (i, sfx) in ALL.iter().enumerate() {
            assert_eq!(*sfx as usize, i, "ALL must be in declaration order");
            let clip = decode(sfx.wav()).unwrap_or_else(|e| panic!("{sfx:?}: {e}"));
            assert!(!clip.samples.is_empty(), "{sfx:?} is empty");
        }
    }
}
