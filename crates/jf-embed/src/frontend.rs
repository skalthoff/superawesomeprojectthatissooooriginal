//! The model's input features: log-compressed mel bands, as Essentia's
//! `TensorflowInputMusiCNN` computes them for the Discogs-EffNet family.
//!
//! 16 kHz mono; 512-sample Hann frames every 256 samples; power spectrum
//! (Essentia's `MelBands` defaults to `type = power`); 96 Slaney-mel triangular bands from 0 to 8 kHz, each of unit
//! area; then `log10(1 + 10000 x)`. Frames are grouped into patches of 128
//! frames, a new patch every 62 frames.

use std::sync::Arc;

use realfft::{RealFftPlanner, RealToComplex};

pub const SAMPLE_RATE: u32 = 16_000;
pub const FRAME: usize = 512;
pub const HOP: usize = 256;
pub const BANDS: usize = 96;
pub const PATCH_FRAMES: usize = 128;
pub const PATCH_HOP: usize = 62;

fn hz_to_mel(f: f64) -> f64 {
    // Slaney: linear below 1 kHz, logarithmic above.
    const F_SP: f64 = 200.0 / 3.0;
    const MIN_LOG_HZ: f64 = 1000.0;
    let min_log_mel = MIN_LOG_HZ / F_SP;
    let logstep = 6.4f64.ln() / 27.0;
    if f < MIN_LOG_HZ {
        f / F_SP
    } else {
        min_log_mel + (f / MIN_LOG_HZ).ln() / logstep
    }
}

fn mel_to_hz(m: f64) -> f64 {
    const F_SP: f64 = 200.0 / 3.0;
    const MIN_LOG_HZ: f64 = 1000.0;
    let min_log_mel = MIN_LOG_HZ / F_SP;
    let logstep = 6.4f64.ln() / 27.0;
    if m < min_log_mel {
        m * F_SP
    } else {
        MIN_LOG_HZ * ((m - min_log_mel) * logstep).exp()
    }
}

/// Turns audio into mel frames.
pub struct Frontend {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    /// `BANDS` filters, each `(first bin, weights)`.
    filters: Vec<(usize, Vec<f32>)>,
}

impl Default for Frontend {
    fn default() -> Self {
        Self::new()
    }
}

impl Frontend {
    #[must_use]
    pub fn new() -> Self {
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FRAME);
        let window = (0..FRAME)
            .map(|n| {
                let x = 2.0 * std::f64::consts::PI * n as f64 / (FRAME - 1) as f64;
                (0.5 - 0.5 * x.cos()) as f32
            })
            .collect();
        let bins = FRAME / 2 + 1;
        let bin_hz = |b: usize| b as f64 * f64::from(SAMPLE_RATE) / FRAME as f64;
        let (lo, hi) = (hz_to_mel(0.0), hz_to_mel(f64::from(SAMPLE_RATE) / 2.0));
        let edges: Vec<f64> = (0..BANDS + 2)
            .map(|i| mel_to_hz(lo + (hi - lo) * i as f64 / (BANDS + 1) as f64))
            .collect();
        let filters = (0..BANDS)
            .map(|b| {
                let (f0, f1, f2) = (edges[b], edges[b + 1], edges[b + 2]);
                // Unit area: the triangle's height is 2 / its width.
                let height = 2.0 / (f2 - f0);
                let mut first = None;
                let mut w = Vec::new();
                for k in 0..bins {
                    let f = bin_hz(k);
                    let v = if f > f0 && f < f2 {
                        if f <= f1 {
                            (f - f0) / (f1 - f0)
                        } else {
                            (f2 - f) / (f2 - f1)
                        }
                    } else {
                        0.0
                    };
                    if v > 0.0 {
                        first.get_or_insert(k);
                        w.push((v * height) as f32);
                    } else if first.is_some() {
                        break;
                    }
                }
                (first.unwrap_or(0), w)
            })
            .collect();
        Self {
            fft,
            window,
            filters,
        }
    }

    /// Mel frames for `samples` (16 kHz mono), `BANDS` values each.
    #[must_use]
    pub fn frames(&self, samples: &[f32]) -> Vec<[f32; BANDS]> {
        if samples.len() < FRAME {
            return Vec::new();
        }
        let n = (samples.len() - FRAME) / HOP + 1;
        let mut input = self.fft.make_input_vec();
        let mut spectrum = self.fft.make_output_vec();
        let mut out = Vec::with_capacity(n);
        for f in 0..n {
            let s = &samples[f * HOP..f * HOP + FRAME];
            for (i, x) in input.iter_mut().enumerate() {
                *x = s[i] * self.window[i];
            }
            if self.fft.process(&mut input, &mut spectrum).is_err() {
                break;
            }
            let mut mel = [0f32; BANDS];
            for (b, (first, w)) in self.filters.iter().enumerate() {
                let e: f32 = w
                    .iter()
                    .enumerate()
                    .map(|(j, &wj)| wj * spectrum[first + j].norm_sqr())
                    .sum();
                mel[b] = (1.0 + 10_000.0 * e).log10();
            }
            out.push(mel);
        }
        out
    }

    /// Patches of `PATCH_FRAMES` frames, flattened row-major
    /// (`[patch][frame][band]`). A clip shorter than one patch is padded
    /// with silence.
    #[must_use]
    pub fn patches(frames: &[[f32; BANDS]]) -> Vec<f32> {
        if frames.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut start = 0;
        loop {
            for i in start..start + PATCH_FRAMES {
                out.extend_from_slice(frames.get(i).unwrap_or(&[0.0; BANDS]));
            }
            start += PATCH_HOP;
            if start + PATCH_FRAMES > frames.len() {
                break;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, secs: f32) -> Vec<f32> {
        (0..(secs * SAMPLE_RATE as f32) as usize)
            .map(|n| (2.0 * std::f32::consts::PI * hz * n as f32 / SAMPLE_RATE as f32).sin() * 0.5)
            .collect()
    }

    #[test]
    fn mel_scale_round_trips_and_is_linear_below_1k() {
        for f in [0.0, 300.0, 999.0, 1000.0, 4000.0, 8000.0] {
            assert!((mel_to_hz(hz_to_mel(f)) - f).abs() < 1e-6, "{f}");
        }
        assert!((hz_to_mel(500.0) - 7.5).abs() < 1e-9);
        assert!((hz_to_mel(1000.0) - 15.0).abs() < 1e-9);
    }

    #[test]
    fn filters_have_unit_area_and_cover_the_range() {
        let fe = Frontend::new();
        assert_eq!(fe.filters.len(), BANDS);
        let bin_hz = f64::from(SAMPLE_RATE) / FRAME as f64;
        for (b, (_, w)) in fe.filters.iter().enumerate().skip(10) {
            // Sampled at the bin spacing, area ≈ sum × spacing.
            let area: f64 = w.iter().map(|&x| f64::from(x)).sum::<f64>() * bin_hz;
            assert!((area - 1.0).abs() < 0.2, "band {b}: {area}");
        }
        // Higher bands start at higher bins.
        assert!(fe.filters[95].0 > fe.filters[50].0);
        assert!(fe.filters[50].0 > fe.filters[10].0);
    }

    #[test]
    fn a_tone_lights_the_band_it_falls_in() {
        let fe = Frontend::new();
        let frames = fe.frames(&tone(1000.0, 1.0));
        assert_eq!(frames.len(), (16_000 - FRAME) / HOP + 1);
        let mid = frames[frames.len() / 2];
        let loudest = (0..BANDS)
            .max_by(|&a, &b| mid[a].total_cmp(&mid[b]))
            .unwrap();
        // 1 kHz is mel 15; bands are spaced (mel(8k) / 97) apart.
        let expected = (15.0 / (hz_to_mel(8000.0) / 97.0)).round() as usize - 1;
        assert!(loudest.abs_diff(expected) <= 1, "{loudest} vs {expected}");
        // Silence is zero after log10(1 + x).
        let quiet = fe.frames(&vec![0.0; 4096]);
        assert!(quiet.iter().all(|f| f.iter().all(|&v| v == 0.0)));
    }

    #[test]
    fn patches_overlap_and_pad() {
        let frames = vec![[1.0; BANDS]; 300];
        let p = Frontend::patches(&frames);
        // Patches start at 0, 62, 124: the next would end past 300.
        assert_eq!(p.len(), 3 * PATCH_FRAMES * BANDS);
        let short = Frontend::patches(&vec![[1.0; BANDS]; 10]);
        assert_eq!(short.len(), PATCH_FRAMES * BANDS);
        assert_eq!(short[10 * BANDS], 0.0);
    }
}
