//! Synthetic episode audio for tests: random melodies with a shared theme
//! and shared credits, so fingerprint matching can be checked end to end.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::missing_panics_doc
)]

use std::path::PathBuf;

pub const RATE: u32 = 22_050;

/// `secs` of a random melody: a new chord every 150 ms.
pub fn melody(seed: u64, secs: u32, out: &mut Vec<i16>) {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let step = RATE as usize * 15 / 100;
    let total = (RATE * secs) as usize;
    let mut i = 0;
    while i < total {
        let f1 = 200.0 + (next() % 1800) as f64;
        let f2 = 200.0 + (next() % 1800) as f64;
        for k in 0..step.min(total - i) {
            let t = (i + k) as f64 / f64::from(RATE);
            let v = 0.3 * (2.0 * std::f64::consts::PI * f1 * t).sin()
                + 0.2 * (2.0 * std::f64::consts::PI * f2 * t).sin();
            out.push((v * 30_000.0) as i16);
        }
        i += step;
    }
}

/// An "episode": `pre` seconds of its own audio, a shared 30 s theme,
/// its own audio, shared credits and a short scene of its own, to
/// `total` seconds, as a WAV file.
pub fn episode(dir: &std::path::Path, name: &str, seed: u64, pre: u32, total: u32) -> PathBuf {
    let mut pcm = Vec::new();
    melody(seed, pre, &mut pcm);
    melody(4242, 30, &mut pcm);
    // 40 s of shared credits, then a 5 s scene of its own.
    melody(seed + 1000, total - pre - 30 - 45, &mut pcm);
    melody(777, 40, &mut pcm);
    melody(seed + 2000, 5, &mut pcm);
    let data: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + data.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend((data.len() as u32).to_le_bytes());
    wav.extend(data);
    let path = dir.join(name);
    std::fs::write(&path, wav).unwrap();
    path
}
