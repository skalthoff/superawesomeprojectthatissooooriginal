//! The OpenVINO path end to end, on a model with Discogs-EffNet's input and
//! output shapes. Needs the OpenVINO runtime: set `OPENVINO_INSTALL_DIR`
//! (or `LD_LIBRARY_PATH`) and `JF_EMBED_TEST_MODEL` to an ONNX file, else
//! it's skipped.

use jf_embed::frontend::{BANDS, Frontend, PATCH_FRAMES};
use jf_embed::{Embedder, OpenVinoEmbedder};

#[test]
fn runs_a_model_on_the_cpu() {
    let Ok(model) = std::env::var("JF_EMBED_TEST_MODEL") else {
        eprintln!("JF_EMBED_TEST_MODEL not set; skipped");
        return;
    };
    let mut e = OpenVinoEmbedder::load(std::path::Path::new(&model), "CPU").unwrap();
    assert!(e.describe().ends_with("@CPU"), "{}", e.describe());
    let tone: Vec<f32> = (0..16_000 * 12)
        .map(|n| (n as f32 * 0.07).sin() * 0.3)
        .collect();
    let fe = Frontend::new();
    let patches = Frontend::patches(&fe.frames(&tone));
    let n = patches.len() / (PATCH_FRAMES * BANDS);
    assert!(n >= 5, "{n}");
    let out = e.embed(&patches).unwrap();
    assert_eq!(out.embedding.len(), 1280);
    assert_eq!(out.styles.as_ref().map(Vec::len), Some(400));
    // A different batch size recompiles and still works.
    let again = e.embed(&patches[..2 * PATCH_FRAMES * BANDS]).unwrap();
    assert_eq!(again.embedding.len(), 1280);
    assert!(out.embedding.iter().all(|x| x.is_finite()));
}
