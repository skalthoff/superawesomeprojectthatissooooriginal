//! Scenario files: the requests one client app makes for one task, in order.
//!
//! ```toml
//! client = "android-tv"
//! title = "Sign in and load the home screen"
//! identity = 'MediaBrowser Client="Android TV", Device="SHIELD", DeviceId="atv-1", Version="0.19.4"'
//!
//! [[step]]
//! req = "POST /Users/AuthenticateByName"
//! json = { Username = "${user}", Pw = "${password}" }
//! save = { token = "AccessToken", user_id = "User.Id" }
//!
//! [[step]]
//! req = "GET /UserViews?userId=${user_id}"
//! expect = { min_items = { Items = 1 } }
//! ```
//!
//! `${name}` is replaced from saved variables (in a JSON body, a value of
//! exactly `"${name:int}"` is sent as a number). Every JSON response is
//! checked against the OpenAPI schema for its route (see [`crate::openapi`]).

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

/// How the client sends its access token.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AuthStyle {
    /// `Authorization: MediaBrowser …, Token="…"` (web, Kotlin SDK, TS SDK).
    #[default]
    Authorization,
    /// Legacy `X-Emby-Authorization: MediaBrowser …, Token="…"`.
    XEmbyAuthorization,
    /// Identity in `X-Emby-Authorization`, token in `X-Emby-Token`.
    XEmbyToken,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    /// Client key, e.g. `jellyfin-web`, `android-tv`.
    pub client: String,
    pub title: String,
    /// Where the request sequence comes from (source file, recording).
    #[serde(default)]
    pub source: String,
    /// The `MediaBrowser …` identity, without the token.
    pub identity: String,
    #[serde(default)]
    pub auth: AuthStyle,
    #[serde(rename = "step")]
    pub steps: Vec<Step>,
    /// File stem, filled in by [`load_dir`].
    #[serde(skip)]
    pub id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// `METHOD /path?query`.
    pub req: String,
    /// Stable name for the known-gaps list; defaults to the method and path.
    pub name: Option<String>,
    /// JSON request body.
    pub json: Option<toml::Value>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub expect: Expect,
    /// Variable name -> JSON path in the response.
    #[serde(default)]
    pub save: BTreeMap<String, String>,
    /// Repeat the request for up to this many seconds until it passes.
    pub retry_secs: Option<u64>,
    /// Non-2xx statuses that are also retried, e.g. 404 from an image route
    /// before the image is attached. Other non-2xx statuses fail at once.
    #[serde(default)]
    pub retry_status: Vec<u16>,
    /// Send without the token, as clients do before login.
    #[serde(default)]
    pub anonymous: bool,
    /// Authenticate with this variable instead of `token` (e.g. an API key).
    /// The step is skipped when the variable is not set.
    pub token_var: Option<String>,
    /// Why the client makes this request; shown in failure messages.
    pub why: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    /// Exact status; by default any 2xx passes.
    pub status: Option<u16>,
    /// Required prefix of the Content-Type header.
    pub content_type: Option<String>,
    /// JSON paths that must exist and be non-null.
    #[serde(default)]
    pub present: Vec<String>,
    /// JSON path -> expected value.
    #[serde(default)]
    pub equals: BTreeMap<String, toml::Value>,
    /// JSON path -> minimum array length.
    #[serde(default)]
    pub min_items: BTreeMap<String, usize>,
    /// Minimum body length in bytes (for media and images).
    pub min_bytes: Option<usize>,
    /// Skip the OpenAPI schema check (for deliberate deviations).
    #[serde(default)]
    pub no_schema: bool,
}

impl Step {
    pub fn method_and_path(&self) -> (&str, &str) {
        let req = self.req.trim();
        req.split_once(char::is_whitespace)
            .map(|(m, p)| (m, p.trim()))
            .unwrap_or(("GET", req))
    }

    /// The key this step has in the known-gaps list.
    pub fn key(&self) -> String {
        if let Some(n) = &self.name {
            return n.clone();
        }
        let (m, p) = self.method_and_path();
        format!("{m} {}", p.split('?').next().unwrap_or(p))
    }
}

impl Scenario {
    pub fn parse(id: &str, text: &str) -> anyhow::Result<Self> {
        let mut s: Self =
            toml::from_str(text).map_err(|e| anyhow::anyhow!("scenario {id}: {e}"))?;
        s.id = id.to_owned();
        // Keys must be unique within a scenario so gaps are unambiguous.
        let mut seen = BTreeMap::new();
        for step in &s.steps {
            if let Some(prev) = seen.insert(step.key(), &step.req) {
                anyhow::bail!(
                    "scenario {id}: steps {prev:?} and {:?} share the key {:?}; give one a `name`",
                    step.req,
                    step.key()
                );
            }
        }
        Ok(s)
    }
}

/// Load every `*.toml` in `dir`, sorted by file name.
pub fn load_dir(dir: &Path) -> anyhow::Result<Vec<Scenario>> {
    let mut paths: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|p| {
            let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("?");
            Scenario::parse(id, &std::fs::read_to_string(p)?)
        })
        .collect()
}
