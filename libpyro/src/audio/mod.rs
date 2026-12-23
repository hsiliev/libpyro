//! Audio CDs (CD-DA), written session-at-once.

mod cue;
mod disc;
mod text;
mod verify;
mod wav;
mod write;

pub use cue::{Gap, Layout, Span};
pub use disc::AudioDisc;
pub use text::{CdText, Pack, TrackText};
pub use verify::{verify, AudioReport};
pub use wav::Wav;
pub use write::{burn, check};

/// Bytes of audio in a sector: 588 stereo samples of 16 bits.
pub const AUDIO_SECTOR: usize = 2352;
