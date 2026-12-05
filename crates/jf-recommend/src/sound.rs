//! How tracks sound: audio embeddings from the analysis task, made small
//! and comparable.
//!
//! Embeddings arrive as 1280 numbers per track. As they're read they're
//! shrunk to [`DIMS`] numbers by [`shrink_embedding`], a fixed sparse random
//! projection (each input lands in four outputs with a random sign; cosines
//! survive it well and it costs a few thousand additions a track). Then
//! they're centred (the mean track is subtracted, which otherwise dominates
//! every cosine; projecting first changes nothing, as both are linear) and
//! normalised, so a dot product is a cosine.
//! 157k tracks take 80 MB, and a nearest-neighbour search over all of them
//! is a few milliseconds.

use std::collections::HashMap;
use std::sync::OnceLock;

use jf_core::item::ItemKind;

use crate::model::Node;
use crate::signals::Ix;
use crate::sparse::top_k;

/// Numbers kept per track.
pub const DIMS: usize = 128;

/// Every track's sound vector.
#[derive(Default)]
pub(crate) struct Sound {
    rows: Vec<f32>,
    items: Vec<Ix>,
    row_of: HashMap<Ix, u32>,
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Outputs each input number lands in.
const FAN_OUT: usize = 4;
/// Inputs with a precomputed place; wider embeddings hash the rest.
const TABLE: usize = 4096;

/// Where input `k` lands: `FAN_OUT` (output, sign) pairs, the same forever.
fn landing(k: usize) -> [(u8, f32); FAN_OUT] {
    let mut s = 0x50D5_EED5_u64 ^ (k as u64).wrapping_mul(0x2545_F491_4F6C_DD1D);
    let mut out = [(0u8, 1.0f32); FAN_OUT];
    for o in &mut out {
        let r = splitmix(&mut s);
        // DIMS is 128, so the low 7 bits pick the output.
        *o = (
            (r % DIMS as u64) as u8,
            if r >> 63 == 0 { 1.0 } else { -1.0 },
        );
    }
    out
}

fn landings() -> &'static [[(u8, f32); FAN_OUT]] {
    static T: OnceLock<Vec<[(u8, f32); FAN_OUT]>> = OnceLock::new();
    T.get_or_init(|| (0..TABLE).map(landing).collect())
}

/// Shrink an embedding to [`DIMS`] numbers. Narrower ones pass unchanged.
/// The projection is fixed, so vectors shrunk on different days compare.
#[must_use]
pub fn shrink_embedding(v: Vec<f32>) -> Vec<f32> {
    if v.len() <= DIMS {
        return v;
    }
    let table = landings();
    let mut out = vec![0f32; DIMS];
    for (k, &x) in v.iter().enumerate() {
        let l = table.get(k).copied().unwrap_or_else(|| landing(k));
        for (d, sign) in l {
            out[d as usize] += sign * x;
        }
    }
    out
}

fn normalize(v: &mut [f32]) -> bool {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 1e-9 {
        v.iter_mut().for_each(|x| *x /= n);
        true
    } else {
        false
    }
}

impl Sound {
    /// Take the tracks' embeddings out of `nodes` (other kinds keep theirs).
    /// They should already be shrunk; a wide one is kept as it is.
    pub(crate) fn build(nodes: &mut [Node]) -> Self {
        let mut raw: Vec<(Ix, Vec<f32>)> = Vec::new();
        for (i, n) in nodes.iter_mut().enumerate() {
            if n.kind == ItemKind::Audio
                && let Some(e) = n.embedding.take()
            {
                raw.push((i as Ix, e));
            }
        }
        // One model's vectors: keep the most common width.
        let mut widths: HashMap<usize, usize> = HashMap::new();
        for (_, e) in &raw {
            *widths.entry(e.len()).or_default() += 1;
        }
        let Some((&width, _)) = widths.iter().max_by_key(|&(w, c)| (*c, *w)) else {
            return Self::default();
        };
        raw.retain(|(_, e)| e.len() == width && e.iter().all(|x| x.is_finite()));
        if width == 0 || raw.is_empty() {
            return Self::default();
        }
        let mut mean = vec![0f64; width];
        for (_, e) in &raw {
            for (m, &x) in mean.iter_mut().zip(e) {
                *m += f64::from(x);
            }
        }
        let n = raw.len() as f64;
        let mean: Vec<f32> = mean.into_iter().map(|m| (m / n) as f32).collect();
        let mut out = Self {
            rows: Vec::with_capacity(raw.len() * width),
            items: Vec::with_capacity(raw.len()),
            row_of: HashMap::with_capacity(raw.len()),
        };
        for (i, e) in raw {
            let mut v: Vec<f32> = e.iter().zip(&mean).map(|(&x, &m)| x - m).collect();
            if normalize(&mut v) {
                out.row_of.insert(i, out.items.len() as u32);
                out.items.push(i);
                out.rows.extend(v);
            }
        }
        out
    }

    fn dims(&self) -> usize {
        if self.items.is_empty() {
            0
        } else {
            self.rows.len() / self.items.len()
        }
    }

    /// Whether any track has been analysed.
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(crate) fn vec(&self, i: Ix) -> Option<&[f32]> {
        let d = self.dims();
        self.row_of
            .get(&i)
            .map(|&r| &self.rows[r as usize * d..(r as usize + 1) * d])
    }

    /// Cosine of two tracks' sound, when both were analysed.
    pub(crate) fn sim(&self, a: Ix, b: Ix) -> Option<f32> {
        Some(dot(self.vec(a)?, self.vec(b)?))
    }

    /// Cosine of a track's sound with a (normalised) query.
    pub(crate) fn sim_to(&self, q: &[f32], i: Ix) -> Option<f32> {
        Some(dot(q, self.vec(i)?))
    }

    /// The normalised weighted mean of some tracks' sound.
    pub(crate) fn centroid(&self, items: impl IntoIterator<Item = (Ix, f32)>) -> Option<Vec<f32>> {
        let mut acc = vec![0f32; self.dims()];
        let mut any = false;
        for (i, w) in items {
            if let Some(v) = self.vec(i) {
                for (a, &x) in acc.iter_mut().zip(v) {
                    *a += w * x;
                }
                any = true;
            }
        }
        (any && normalize(&mut acc)).then_some(acc)
    }

    /// The `k` tracks sounding most like `q`, among those `keep` allows.
    pub(crate) fn nearest(&self, q: &[f32], k: usize, keep: impl Fn(Ix) -> bool) -> Vec<(Ix, f32)> {
        let d = self.dims();
        if d == 0 || q.len() != d {
            return Vec::new();
        }
        let scored: Vec<(Ix, f32)> = self
            .items
            .iter()
            .enumerate()
            .filter(|&(_, &i)| keep(i))
            .map(|(r, &i)| (i, dot(q, &self.rows[r * d..(r + 1) * d])))
            .collect();
        top_k(scored, k)
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
