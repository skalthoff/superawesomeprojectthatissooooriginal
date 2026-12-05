//! Recommendations for jellyfin-rs.
//!
//! Everything runs locally and in memory. A [`Model`] is built from a
//! [`Snapshot`] of the library and the play log, then answers queries in
//! milliseconds:
//!
//! - [`Model::similar`] for `/Items/{id}/Similar` and its per-type variants,
//! - [`Model::suggestions`] for `/Items/Suggestions`,
//! - [`Model::movie_recommendations`] for `/Movies/Recommendations`,
//! - [`Model::instant_mix`] for every `InstantMix` route.
//!
//! Three kinds of evidence are blended:
//!
//! 1. **Taste**, per user, from the play log: finished plays count for an
//!    item, skips and quick abandons against it, favourites and ratings
//!    on top, older plays counting for less. Episodes roll up into their
//!    series; tracks into albums and artists.
//! 2. **Collaborative** links between items: titles liked by the same
//!    people, and tracks, albums and artists played near each other in a
//!    listening session.
//! 3. **Content** similarity: TF-IDF over genres, people, studios, tags,
//!    collections, artists and decade, plus computed embeddings where a
//!    feature job has stored them.
//!
//! The model is rebuilt in the background as new plays arrive; a build over
//! the full kenmore library takes a few seconds and a few hundred MB.

pub mod home;
mod input;
mod mix;
mod model;
mod personal;
mod query;
mod signals;
mod sound;
mod sparse;

pub use input::{
    EventInput, EventKind, ItemInput, Snapshot, StreamingSignal, UserDataInput, WorldInput,
};
pub use mix::MixSeed;
pub use model::{Model, Params};
pub use personal::{PersonalMix, PersonalMixKind, PersonalMixOptions};
pub use query::{Category, RecommendationKind, Scope};
pub use sound::{DIMS as SOUND_DIMS, shrink_embedding};
