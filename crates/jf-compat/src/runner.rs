//! Runs scenarios against a server over HTTP.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::openapi::{Severity, Spec};
use crate::scenario::{AuthStyle, Scenario, Step};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
    /// Not sent: it needs a value an earlier failed step should have given.
    Skip,
}

#[derive(Debug, Clone)]
pub struct StepResult {
    pub key: String,
    /// The request as sent (variables filled in).
    pub req: String,
    pub status: Option<u16>,
    pub outcome: Outcome,
    /// Why it failed, plus schema warnings.
    pub notes: Vec<String>,
    /// The OpenAPI operation it hit, `METHOD /Template`.
    pub operation: Option<String>,
    pub why: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ScenarioResult {
    pub id: String,
    pub client: String,
    pub title: String,
    pub steps: Vec<StepResult>,
}

pub type Vars = HashMap<String, String>;

/// Variables that stay local to the scenario that saved them.
const LOCAL_VARS: &[&str] = &["token"];

pub struct Runner {
    pub base: String,
    pub spec: Spec,
    http: reqwest::Client,
    pub globals: Vars,
    /// Operation -> number of requests that hit it.
    pub coverage: HashMap<String, usize>,
    /// Upper bound for a step's `retry_secs`.
    pub max_wait: Duration,
}

impl Runner {
    pub fn new(base: &str, globals: Vars) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
            spec: Spec::jellyfin(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("http client"),
            globals,
            coverage: HashMap::new(),
            max_wait: Duration::from_secs(600),
        }
    }

    /// Run setup scenarios (ids starting with `_`) first, exporting what
    /// they save, then the client scenarios, each with its own variables.
    pub async fn run_all(&mut self, scenarios: &[Scenario]) -> Vec<ScenarioResult> {
        let (setup, clients): (Vec<_>, Vec<_>) =
            scenarios.iter().partition(|s| s.id.starts_with('_'));
        let mut out = Vec::new();
        for s in setup {
            let mut vars = self.globals.clone();
            out.push(self.run(s, &mut vars).await);
            for (k, v) in vars {
                if !LOCAL_VARS.contains(&k.as_str()) {
                    self.globals.insert(k, v);
                }
            }
        }
        for s in clients {
            let mut vars = self.globals.clone();
            out.push(self.run(s, &mut vars).await);
        }
        out
    }

    pub async fn run(&mut self, scenario: &Scenario, vars: &mut Vars) -> ScenarioResult {
        let mut steps = Vec::new();
        for step in &scenario.steps {
            steps.push(self.run_step(scenario, step, vars).await);
        }
        ScenarioResult {
            id: scenario.id.clone(),
            client: scenario.client.clone(),
            title: scenario.title.clone(),
            steps,
        }
    }

    async fn run_step(&mut self, scenario: &Scenario, step: &Step, vars: &mut Vars) -> StepResult {
        let (method, raw_path) = step.method_and_path();
        let mut result = StepResult {
            key: step.key(),
            req: step.req.clone(),
            status: None,
            outcome: Outcome::Skip,
            notes: Vec::new(),
            operation: None,
            why: step.why.clone(),
        };
        let mut missing = Vec::new();
        let path = fill(raw_path, vars, &mut missing);
        let body = step.json.as_ref().map(|j| {
            let mut v = serde_json::to_value(j).unwrap_or(Value::Null);
            fill_json(&mut v, vars, &mut missing);
            v
        });
        let headers: Vec<(String, String)> = step
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), fill(v, vars, &mut missing)))
            .collect();
        if let Some(t) = &step.token_var
            && !vars.contains_key(t)
        {
            missing.push(t.clone());
        }
        // Expectations may name variables too; a missing one means skip.
        let e = &step.expect;
        for text in e
            .present
            .iter()
            .chain(e.equals.keys())
            .chain(e.min_items.keys())
        {
            fill(text, vars, &mut missing);
        }
        for v in e.equals.values() {
            if let Some(text) = v.as_str() {
                fill(text, vars, &mut missing);
            }
        }
        if !missing.is_empty() {
            missing.sort();
            missing.dedup();
            result.notes.push(format!(
                "skipped: needs {} from an earlier step",
                missing.join(", ")
            ));
            return result;
        }
        result.req = format!("{method} {path}");
        let op = self.spec.find(method, &path);
        if let Some(op) = op {
            let key = format!("{} {}", op.method, op.template);
            *self.coverage.entry(key.clone()).or_default() += 1;
            result.operation = Some(key);
        }

        let wait = Duration::from_secs(step.retry_secs.unwrap_or(0)).min(self.max_wait);
        let deadline = Instant::now() + wait;
        loop {
            let mut notes = Vec::new();
            let mut saved = Vec::new();
            let resp = self
                .send(scenario, step, method, &path, &headers, body.as_ref(), vars)
                .await;
            match resp {
                Err(e) => notes.push(format!("request failed: {e}")),
                Ok((status, content_type, bytes)) => {
                    result.status = Some(status);
                    self.evaluate(
                        step,
                        vars,
                        method,
                        &path,
                        status,
                        &content_type,
                        &bytes,
                        &mut notes,
                        &mut saved,
                    );
                }
            }
            let failed = notes.iter().any(|n| !n.starts_with("warning:"));
            // Only wait on a route that answers; a 404 will not fix itself,
            // unless the step says that status is transient.
            let answered = result
                .status
                .is_some_and(|s| (200..300).contains(&s) || step.retry_status.contains(&s));
            if !failed || !answered || Instant::now() >= deadline {
                result.outcome = if failed { Outcome::Fail } else { Outcome::Pass };
                result.notes = notes;
                if !failed {
                    vars.extend(saved);
                }
                return result;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send(
        &self,
        scenario: &Scenario,
        step: &Step,
        method: &str,
        path: &str,
        headers: &[(String, String)],
        body: Option<&Value>,
        vars: &Vars,
    ) -> anyhow::Result<(u16, String, Vec<u8>)> {
        let method = reqwest::Method::from_bytes(method.as_bytes())?;
        let mut req = self.http.request(method, format!("{}{path}", self.base));
        let token = vars
            .get(step.token_var.as_deref().unwrap_or("token"))
            .filter(|_| !step.anonymous);
        let identity = scenario.identity.clone();
        let with_token = |id: &str| match token {
            Some(t) => format!("{id}, Token=\"{t}\""),
            None => id.to_owned(),
        };
        req = match scenario.auth {
            AuthStyle::Authorization => req.header("Authorization", with_token(&identity)),
            AuthStyle::XEmbyAuthorization => {
                req.header("X-Emby-Authorization", with_token(&identity))
            }
            AuthStyle::XEmbyToken => {
                let r = req.header("X-Emby-Authorization", identity);
                match token {
                    Some(t) => r.header("X-Emby-Token", t),
                    None => r,
                }
            }
        };
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if let Some(b) = body {
            req = req
                .header("Content-Type", "application/json")
                .body(b.to_string());
        }
        let resp = req.send().await?;
        let status = resp.status().as_u16();
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let bytes = resp.bytes().await?.to_vec();
        Ok((status, ct, bytes))
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate(
        &self,
        step: &Step,
        vars: &Vars,
        method: &str,
        path: &str,
        status: u16,
        content_type: &str,
        bytes: &[u8],
        notes: &mut Vec<String>,
        saved: &mut Vec<(String, String)>,
    ) {
        let e = &step.expect;
        match e.status {
            Some(want) if want != status => {
                notes.push(format!("status {status}, expected {want}"));
                return;
            }
            None if !(200..300).contains(&status) => {
                notes.push(format!("status {status}"));
                return;
            }
            _ => {}
        }
        if let Some(prefix) = &e.content_type
            && !content_type
                .to_ascii_lowercase()
                .starts_with(&prefix.to_ascii_lowercase())
        {
            notes.push(format!("Content-Type {content_type:?}, expected {prefix}…"));
        }
        if let Some(min) = e.min_bytes
            && bytes.len() < min
        {
            notes.push(format!("{} bytes, expected at least {min}", bytes.len()));
        }

        let is_json = content_type.contains("json");
        let json: Option<Value> = if is_json && !bytes.is_empty() {
            match serde_json::from_slice(bytes) {
                Ok(v) => Some(v),
                Err(err) => {
                    notes.push(format!("invalid JSON: {err}"));
                    return;
                }
            }
        } else {
            None
        };

        if !e.no_schema
            && (200..300).contains(&status)
            && method != "HEAD"
            && let Some(op) = self.spec.find(method, path)
            && let Some(schema) = op.json_schema(200).or_else(|| op.json_schema(status))
        {
            match &json {
                Some(v) => {
                    for issue in self.spec.check(schema, v) {
                        let prefix = match issue.severity {
                            Severity::Error => "schema",
                            Severity::Warning => "warning: schema",
                        };
                        notes.push(format!("{prefix}: {issue}"));
                    }
                }
                None => notes.push(format!(
                    "empty or non-JSON body (Content-Type {content_type:?}); clients expect JSON here"
                )),
            }
        }

        let need_json = !e.present.is_empty()
            || !e.equals.is_empty()
            || !e.min_items.is_empty()
            || !step.save.is_empty();
        if need_json && json.is_none() {
            notes.push("expected a JSON body".into());
            return;
        }
        let Some(v) = json else { return };
        let mut unused = Vec::new();
        let mut f = |s: &str| fill(s, vars, &mut unused);
        for p in &e.present {
            let p = f(p);
            if get_path(&v, &p).is_none_or(Value::is_null) {
                notes.push(format!("{p} is missing"));
            }
        }
        for (p, want) in &e.equals {
            let p = f(p);
            let mut want = serde_json::to_value(want).unwrap_or(Value::Null);
            if let Value::String(w) = &mut want {
                *w = f(w);
            }
            match get_path(&v, &p) {
                Some(got) if loose_eq(got, &want) => {}
                got => notes.push(format!(
                    "{p} is {}, expected {want}",
                    got.map_or("missing".into(), Value::to_string)
                )),
            }
        }
        for (p, min) in &e.min_items {
            let n = get_path(&v, p).and_then(Value::as_array).map(Vec::len);
            if n.unwrap_or(0) < *min {
                notes.push(format!(
                    "{p} has {} items, expected at least {min}",
                    n.map_or("no".into(), |n| n.to_string())
                ));
            }
        }
        for (name, p) in &step.save {
            match get_path(&v, p).and_then(scalar) {
                Some(s) => saved.push((name.clone(), s)),
                None => notes.push(format!("{p} is missing (needed later as ${{{name}}})")),
            }
        }
    }
}

/// Numbers compare by value, strings case-sensitively.
fn loose_eq(a: &Value, b: &Value) -> bool {
    // A saved variable is text: `"${index}"` matches the number 2.
    let num = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x == y,
        (Some(x), None) => num(b) == Some(x),
        _ => a == b,
    }
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Replace `${name}` from `vars`; record names that are not set.
pub fn fill(s: &str, vars: &Vars, missing: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match vars.get(name) {
            Some(v) => out.push_str(v),
            None => missing.push(name.to_owned()),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn fill_json(v: &mut Value, vars: &Vars, missing: &mut Vec<String>) {
    match v {
        // `"${name:int}"` sends the saved value as a JSON number.
        Value::String(s) => {
            let int = s
                .strip_prefix("${")
                .and_then(|r| r.strip_suffix(":int}"))
                .filter(|n| !n.contains('}'));
            match int {
                Some(name) => match vars.get(name).and_then(|x| x.parse::<i64>().ok()) {
                    Some(n) => *v = n.into(),
                    None => missing.push(name.to_owned()),
                },
                None => *s = fill(s, vars, missing),
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| fill_json(x, vars, missing)),
        Value::Object(o) => o.values_mut().for_each(|x| fill_json(x, vars, missing)),
        _ => {}
    }
}

/// Look up `Items.0.Id`, `Items[CollectionType=movies].Id`,
/// `MediaStreams[Type=Subtitle].Index`.
pub fn get_path<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = v;
    for seg in split_path(path) {
        let (name, filter) = match seg.find('[') {
            Some(i) if seg.ends_with(']') => (&seg[..i], Some(&seg[i + 1..seg.len() - 1])),
            _ => (seg, None),
        };
        if !name.is_empty() {
            cur = match cur {
                Value::Object(o) => o.get(name)?,
                Value::Array(a) => a.get(name.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        if let Some(f) = filter {
            let (k, want) = f.split_once('=')?;
            cur = cur.as_array()?.iter().find(|item| {
                get_path(item, k)
                    .and_then(scalar)
                    .is_some_and(|got| got == want)
            })?;
        }
    }
    Some(cur)
}

/// Split on dots that are not inside `[...]`.
fn split_path(path: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0usize, 0);
    for (i, c) in path.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            '.' if depth == 0 => {
                out.push(&path[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&path[start..]);
    out.retain(|s| !s.is_empty());
    out
}

/// Group results by client: (client, passed, failed, skipped).
pub fn tally(results: &[ScenarioResult]) -> BTreeMap<String, (usize, usize, usize)> {
    let mut out: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    for r in results {
        let e = out.entry(r.client.clone()).or_default();
        for s in &r.steps {
            match s.outcome {
                Outcome::Pass => e.0 += 1,
                Outcome::Fail => e.1 += 1,
                Outcome::Skip => e.2 += 1,
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths() {
        let v = json!({"Items": [{"Id": "a", "CollectionType": "movies"}, {"Id": "b", "CollectionType": "tvshows"}], "N": 2});
        assert_eq!(get_path(&v, "Items.1.Id").unwrap(), "b");
        assert_eq!(
            get_path(&v, "Items[CollectionType=tvshows].Id").unwrap(),
            "b"
        );
        assert!(get_path(&v, "Items[CollectionType=music].Id").is_none());
        assert_eq!(get_path(&v, "N").unwrap(), 2);
        let s = json!([{"Now": {"Id": "x"}, "P": 1}]);
        assert_eq!(get_path(&s, "[Now.Id=x].P").unwrap(), 1);
        assert!(get_path(&v, "").unwrap().is_object());
    }

    #[test]
    fn templates() {
        let vars: Vars = [("a".into(), "1".into())].into();
        let mut missing = Vec::new();
        assert_eq!(fill("/x/${a}/${b}", &vars, &mut missing), "/x/1/");
        assert_eq!(missing, ["b"]);
    }
}
