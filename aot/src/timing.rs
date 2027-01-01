//! Scanline budgets for both the static Wasm emitter and native execution.
//! The extra line number marks a continuation with no new scanline event.
pub const LINES: u32 = 263;
pub const SOLO: (i32, i32) = (1, 1700);
pub const DUAL: (i32, i32) = (16, 106);
pub const INTERLEAVED_CYCLES: i32 = DUAL.1;
pub const SOUND_CYCLES: i32 = 716;
pub const DSP_CYCLES: i32 = 850;
