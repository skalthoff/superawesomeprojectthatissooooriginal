//! Keeps the recommendation model current.
//!
//! The model is rebuilt off the async runtime whenever what it reads has
//! changed (a cheap fingerprint query decides), and swapped in whole, so
//! requests never wait on a build except the very first.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use jf_core::id::JfId;
use jf_db::{Db, DbError, LbKind};
use jf_recommend::{
    EventInput, EventKind, ItemInput, Model, Params, Snapshot, StreamingSignal, UserDataInput,
    WorldInput,
};
use tokio::sync::Mutex;

/// Why a rebuild failed.
#[derive(Debug, thiserror::Error)]
pub enum RecommendError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("model build failed: {0}")]
    Task(String),
}

/// Shared handle to the current model. Cheap to clone.
#[derive(Clone)]
pub struct Recommender {
    db: Db,
    model: Arc<RwLock<Option<Arc<Model>>>>,
    /// Fingerprint of the data behind the current model; also serialises builds.
    built_from: Arc<Mutex<Option<String>>>,
}

impl Recommender {
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self {
            db,
            model: Arc::new(RwLock::new(None)),
            built_from: Arc::new(Mutex::new(None)),
        }
    }

    /// The current model, building it first if there is none yet.
    pub async fn model(&self) -> Result<Arc<Model>, RecommendError> {
        if let Some(m) = self.current() {
            return Ok(m);
        }
        self.refresh().await?;
        Ok(self.current().unwrap_or_else(|| Arc::new(Model::empty())))
    }

    /// The current model, without waiting for a build.
    #[must_use]
    pub fn built(&self) -> Option<Arc<Model>> {
        self.current()
    }

    fn current(&self) -> Option<Arc<Model>> {
        self.model.read().ok().and_then(|g| g.clone())
    }

    /// Rebuild if the library or play history changed since the last build.
    /// Returns whether a rebuild happened.
    pub async fn refresh(&self) -> Result<bool, RecommendError> {
        let mut built_from = self.built_from.lock().await;
        let fp = self.db.rec_fingerprint().await?;
        if built_from.as_deref() == Some(fp.as_str()) && self.current().is_some() {
            return Ok(false);
        }
        let started = std::time::Instant::now();
        let snapshot = load(&self.db).await?;
        let (items, events) = (snapshot.items.len(), snapshot.events.len());
        let model = tokio::task::spawn_blocking(move || {
            Model::build(snapshot, Params::default(), chrono::Utc::now())
        })
        .await
        .map_err(|e| RecommendError::Task(e.to_string()))?;
        if let Ok(mut g) = self.model.write() {
            *g = Some(Arc::new(model));
        }
        *built_from = Some(fp);
        tracing::info!(
            items,
            events,
            ms = started.elapsed().as_millis() as u64,
            "recommendation model rebuilt"
        );
        Ok(true)
    }

    /// Build now, then check for changes every `every`. Nothing is built
    /// while `busy` says so (a library refresh changes items all the time;
    /// building once it's done is enough). Requests still build a first
    /// model on demand.
    pub fn spawn_periodic(
        &self,
        every: Duration,
        busy: impl Fn() -> bool + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if busy() {
                    continue;
                }
                if let Err(e) = this.refresh().await {
                    tracing::warn!(error = %e, "recommendation rebuild failed");
                }
            }
        })
    }
}

/// Read everything the engine needs.
pub async fn load(db: &Db) -> Result<Snapshot, DbError> {
    let rows = db.rec_items().await?;
    let mut external: HashMap<JfId, Vec<(String, String)>> = HashMap::new();
    for (id, p, v) in db.rec_external_ids().await? {
        external.entry(id).or_default().push((p, v));
    }
    let mut embeddings: HashMap<JfId, Vec<f32>> = db
        .rec_embeddings(jf_recommend::shrink_embedding)
        .await?
        .into_iter()
        .collect();
    let items = rows
        .into_iter()
        .map(|r| {
            let mut it = ItemInput {
                parent_id: r.parent_id,
                album_id: r.album_id,
                series_id: r.series_id,
                library_id: r.library_id,
                production_year: r.production_year,
                community_rating: r.community_rating,
                run_time_ticks: r.run_time_ticks,
                created_at: r.created_at,
                provider_ids: external.remove(&r.id).unwrap_or_default(),
                embedding: embeddings.remove(&r.id),
                ..ItemInput::new(r.id, r.kind, r.name)
            };
            it.apply_metadata(&r.metadata);
            it
        })
        .collect();
    let user_data = db
        .rec_user_data()
        .await?
        .into_iter()
        .map(|u| UserDataInput {
            user_id: u.user_id,
            item_id: u.item_id,
            played: u.played,
            play_count: u.play_count,
            last_played_at: u.last_played_at,
            is_favorite: u.is_favorite,
            rating: u.rating,
        })
        .collect();
    let events = db
        .rec_events()
        .await?
        .into_iter()
        .filter_map(|e| {
            Some(EventInput {
                kind: EventKind::parse(&e.event)?,
                user_id: e.user_id,
                item_id: e.item_id,
                play_session_id: e.play_session_id,
                position_ticks: e.position_ticks,
                duration_ticks: e.duration_ticks,
                at: e.occurred_at,
            })
        })
        .collect();
    let mut playlists: Vec<(JfId, Vec<JfId>)> = Vec::new();
    for (p, item) in db.rec_playlist_entries().await? {
        match playlists.last_mut() {
            Some((last, entries)) if *last == p => entries.push(item),
            _ => playlists.push((p, vec![item])),
        }
    }
    let world = WorldInput {
        similar_artists: db.rec_lb_similar().await?,
        artist_listeners: db.rec_lb_listeners(LbKind::Artist).await?,
        recording_listeners: db.rec_lb_listeners(LbKind::Recording).await?,
    };
    let streaming = db
        .rec_streaming_taste()
        .await?
        .into_iter()
        .map(
            |(user, kind, rank, item, artist, score, at)| StreamingSignal {
                user,
                kind,
                rank,
                item,
                artist,
                confidence: score.map_or(1.0, |s| s as f32),
                at,
            },
        )
        .collect();
    Ok(Snapshot {
        items,
        user_data,
        events,
        playlists,
        world,
        streaming,
    })
}
