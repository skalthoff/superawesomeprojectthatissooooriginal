//! Sparse feature vectors and the small helpers built on them.

use std::collections::HashMap;

/// A sparse vector: `(token, weight)` sorted by token, usually unit length.
pub type SparseVec = Vec<(u32, f32)>;

/// Interns feature names (`g:drama`, `ar:boards of canada`) as numbers.
#[derive(Default)]
pub struct Vocab {
    ids: HashMap<String, u32>,
}

impl Vocab {
    pub fn id(&mut self, token: &str) -> u32 {
        if let Some(&i) = self.ids.get(token) {
            return i;
        }
        let i = u32::try_from(self.ids.len()).unwrap_or(u32::MAX);
        self.ids.insert(token.to_owned(), i);
        i
    }
}

/// A bag of tokens with weights, before IDF and normalisation.
#[derive(Default, Clone)]
pub struct Bag(pub HashMap<u32, f32>);

impl Bag {
    pub fn add(&mut self, token: u32, w: f32) {
        *self.0.entry(token).or_insert(0.0) += w;
    }

    /// Like [`Self::add`], but repeated adds don't stack past `w`.
    pub fn set_max(&mut self, token: u32, w: f32) {
        let e = self.0.entry(token).or_insert(0.0);
        if w > *e {
            *e = w;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Turn bags into unit-length TF-IDF vectors. Document frequency is counted
/// within `bags`, so each group of comparable items gets its own weights.
pub fn tfidf(bags: &[Bag]) -> Vec<SparseVec> {
    let mut df: HashMap<u32, u32> = HashMap::new();
    let mut docs = 0u32;
    for b in bags {
        if b.is_empty() {
            continue;
        }
        docs += 1;
        for &t in b.0.keys() {
            *df.entry(t).or_insert(0) += 1;
        }
    }
    let n = f64::from(docs.max(1));
    bags.iter()
        .map(|b| {
            let mut v: SparseVec =
                b.0.iter()
                    .map(|(&t, &w)| {
                        let d = f64::from(*df.get(&t).unwrap_or(&1));
                        // Smoothed so a token on every item still counts a little.
                        let idf = ((n + 1.0) / (d + 0.5)).ln().max(0.05) as f32;
                        (t, w * idf)
                    })
                    .filter(|&(_, w)| w > 0.0)
                    .collect();
            v.sort_unstable_by_key(|&(t, _)| t);
            normalize(&mut v);
            v
        })
        .collect()
}

pub fn normalize(v: &mut SparseVec) {
    let norm = v.iter().map(|&(_, w)| w * w).sum::<f32>().sqrt();
    if norm > 0.0 {
        for e in v.iter_mut() {
            e.1 /= norm;
        }
    }
}

/// Dot product of two sorted sparse vectors.
pub fn dot(a: &[(u32, f32)], b: &[(u32, f32)]) -> f32 {
    let (mut i, mut j, mut s) = (0, 0, 0.0);
    while i < a.len() && j < b.len() {
        match a[i].0.cmp(&b[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                s += a[i].1 * b[j].1;
                i += 1;
                j += 1;
            }
        }
    }
    s
}

/// Weighted sum of sparse vectors, as a sorted vector (not normalised).
pub fn weighted_sum<'a>(parts: impl IntoIterator<Item = (&'a SparseVec, f32)>) -> SparseVec {
    let mut acc: HashMap<u32, f32> = HashMap::new();
    for (v, w) in parts {
        for &(t, x) in v {
            *acc.entry(t).or_insert(0.0) += x * w;
        }
    }
    let mut out: SparseVec = acc.into_iter().filter(|&(_, w)| w != 0.0).collect();
    out.sort_unstable_by_key(|&(t, _)| t);
    out
}

/// Cosine similarity of two dense vectors (embeddings).
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut ab, mut aa, mut bb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    if aa == 0.0 || bb == 0.0 {
        0.0
    } else {
        ab / (aa.sqrt() * bb.sqrt())
    }
}

/// Keep the `k` largest entries of `v`, sorted descending.
pub fn top_k<T: Copy>(mut v: Vec<(T, f32)>, k: usize) -> Vec<(T, f32)> {
    if v.len() > k {
        v.select_nth_unstable_by(k, |a, b| b.1.total_cmp(&a.1));
        v.truncate(k);
    }
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_matches_only_shared_tokens() {
        let a = vec![(1, 0.6), (3, 0.8)];
        let b = vec![(2, 1.0), (3, 0.5)];
        assert!((dot(&a, &b) - 0.4).abs() < 1e-6);
    }

    #[test]
    fn rare_tokens_weigh_more() {
        let mut bags = vec![Bag::default(); 4];
        for b in &mut bags {
            b.add(0, 1.0); // on every item
        }
        bags[0].add(1, 1.0); // rare
        let v = tfidf(&bags);
        let w0 = v[0].iter().find(|e| e.0 == 0).unwrap().1;
        let w1 = v[0].iter().find(|e| e.0 == 1).unwrap().1;
        assert!(w1 > w0);
        let norm: f32 = v[0].iter().map(|e| e.1 * e.1).sum();
        assert!((norm - 1.0).abs() < 1e-5);
    }

    #[test]
    fn top_k_sorts_descending() {
        let v = vec![(1, 0.1), (2, 0.9), (3, 0.5), (4, 0.7)];
        assert_eq!(top_k(v, 2), vec![(2, 0.9), (4, 0.7)]);
    }
}
