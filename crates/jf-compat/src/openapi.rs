//! Response checks against Jellyfin's OpenAPI document, with the decoding
//! rules of the official Kotlin SDK.
//!
//! Android TV and the Android app decode every response with
//! `org.jellyfin.sdk` (kotlinx.serialization, `ignoreUnknownKeys`,
//! `explicitNulls = false`, `coerceInputValues`). Its generator turns each
//! OpenAPI property without `nullable: true` into a non-null Kotlin field,
//! so a server that leaves such a field out, sends `null`, or sends the wrong
//! JSON type makes the app throw. Those are [`Severity::Error`]. Values the
//! SDK swallows silently (an unknown enum member on a nullable field, a date
//! without a zone) are [`Severity::Warning`]: the app keeps working but the
//! data is lost.
//!
//! The web client, Jellify and Seerr are more lenient than this, so passing
//! these checks covers them too.

use std::collections::HashMap;
use std::fmt;

use serde_json::{Map, Value};

const SPEC: &str = include_str!("../spec/jellyfin-openapi-12.4.0.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Warning,
    Error,
}

/// One problem found in a response body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub severity: Severity,
    /// JSON path, e.g. `Items[0].UserData.PlayCount`.
    pub at: String,
    pub message: String,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let at = if self.at.is_empty() { "$" } else { &self.at };
        write!(f, "{at}: {}", self.message)
    }
}

#[derive(Debug)]
enum Seg {
    /// Lowercased literal segment.
    Lit(String),
    /// `{param}`, possibly with literal text around it (`stream.{container}`).
    Param { prefix: String, suffix: String },
}

/// One operation (method + path template) from the document.
#[derive(Debug)]
pub struct Operation {
    pub method: String,
    pub template: String,
    segs: Vec<Seg>,
    /// Status code -> content type -> schema (`Value::Null` when the
    /// content type has no schema). Empty map for a body-less response.
    responses: Vec<(u16, Vec<(String, Value)>)>,
}

impl Operation {
    /// Whether `status` is one the document lists for this operation.
    pub fn documents_status(&self, status: u16) -> bool {
        self.responses.iter().any(|(s, _)| *s == status)
    }

    /// The JSON schema for a response with this status, if it has one.
    pub fn json_schema(&self, status: u16) -> Option<&Value> {
        self.responses
            .iter()
            .find(|(s, _)| *s == status)?
            .1
            .iter()
            .find(|(ct, _)| ct.starts_with("application/json"))
            .map(|(_, s)| s)
            .filter(|s| !s.is_null())
    }

    /// Content types the document lists for this status.
    pub fn content_types(&self, status: u16) -> Vec<&str> {
        self.responses
            .iter()
            .find(|(s, _)| *s == status)
            .map(|(_, c)| c.iter().map(|(ct, _)| ct.as_str()).collect())
            .unwrap_or_default()
    }
}

/// The parsed OpenAPI document.
pub struct Spec {
    pub version: String,
    ops: Vec<Operation>,
    schemas: Map<String, Value>,
}

impl Spec {
    /// The vendored Jellyfin 12.4 document.
    pub fn jellyfin() -> Self {
        Self::parse(SPEC).expect("vendored OpenAPI document is valid")
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let doc: Value = serde_json::from_str(text)?;
        let version = doc["info"]["version"].as_str().unwrap_or("").to_owned();
        let schemas = doc["components"]["schemas"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let mut ops = Vec::new();
        for (template, methods) in doc["paths"].as_object().into_iter().flatten() {
            for (method, op) in methods.as_object().into_iter().flatten() {
                let mut responses = Vec::new();
                for (code, resp) in op["responses"].as_object().into_iter().flatten() {
                    let Ok(code) = code.parse::<u16>() else {
                        continue;
                    };
                    let content = resp["content"]
                        .as_object()
                        .map(|c| {
                            c.iter()
                                .map(|(ct, v)| (ct.clone(), v["schema"].clone()))
                                .collect()
                        })
                        .unwrap_or_default();
                    responses.push((code, content));
                }
                ops.push(Operation {
                    method: method.to_ascii_uppercase(),
                    template: template.clone(),
                    segs: parse_template(template),
                    responses,
                });
            }
        }
        Ok(Self {
            version,
            ops,
            schemas,
        })
    }

    /// The operation a request goes to, matching paths case-insensitively
    /// like ASP.NET. When several templates match, the one with the most
    /// literal segments wins (`/Items/Latest` over `/Items/{itemId}`).
    pub fn find(&self, method: &str, path: &str) -> Option<&Operation> {
        let parts: Vec<String> = path
            .split('?')
            .next()
            .unwrap_or("")
            .trim_matches('/')
            .split('/')
            .map(str::to_ascii_lowercase)
            .collect();
        let method = if method.eq_ignore_ascii_case("HEAD") {
            "GET"
        } else {
            method
        };
        self.ops
            .iter()
            .filter(|op| op.method.eq_ignore_ascii_case(method) && op.segs.len() == parts.len())
            .filter_map(|op| {
                let mut literal = 0;
                for (seg, part) in op.segs.iter().zip(&parts) {
                    match seg {
                        Seg::Lit(l) if l == part => literal += 1,
                        Seg::Lit(_) => return None,
                        Seg::Param { prefix, suffix } => {
                            if part.len() <= prefix.len() + suffix.len()
                                || !part.starts_with(prefix.as_str())
                                || !part.ends_with(suffix.as_str())
                            {
                                return None;
                            }
                        }
                    }
                }
                Some((literal, op))
            })
            .max_by_key(|(literal, _)| *literal)
            .map(|(_, op)| op)
    }

    /// Check `value` against `schema` with the Kotlin SDK's rules.
    pub fn check(&self, schema: &Value, value: &Value) -> Vec<Issue> {
        let mut issues = Vec::new();
        self.check_at(schema, value, &mut String::new(), &mut issues, 0);
        issues
    }

    /// Follow `$ref` and single-member `allOf`, collecting the wrapper's
    /// `nullable` / `default` on the way.
    fn resolve<'a>(&'a self, mut schema: &'a Value) -> Resolved<'a> {
        let mut nullable = false;
        let mut has_default = false;
        for _ in 0..16 {
            nullable |= schema["nullable"].as_bool() == Some(true);
            has_default |= schema.get("default").is_some();
            if let Some(r) = schema["$ref"].as_str() {
                match r
                    .strip_prefix("#/components/schemas/")
                    .and_then(|n| self.schemas.get(n))
                {
                    Some(next) => schema = next,
                    None => break,
                }
            } else if let Some([only]) = schema["allOf"].as_array().map(Vec::as_slice) {
                // An inline enum next to the allOf restates the referenced
                // enum; the reference is authoritative.
                schema = only;
            } else {
                break;
            }
        }
        Resolved {
            schema,
            nullable,
            has_default,
        }
    }

    fn check_at(
        &self,
        schema: &Value,
        value: &Value,
        at: &mut String,
        issues: &mut Vec<Issue>,
        depth: usize,
    ) {
        if depth > 40 {
            return;
        }
        let r = self.resolve(schema);
        let s = r.schema;
        let mut push = |severity, message: String, at: &str| {
            issues.push(Issue {
                severity,
                at: at.to_owned(),
                message,
            });
        };

        if value.is_null() {
            if !r.nullable && !r.has_default && !is_any(s) {
                push(
                    Severity::Error,
                    "null where the Kotlin SDK needs a value".into(),
                    at,
                );
            }
            return;
        }

        if let Some(options) = s["oneOf"].as_array().or_else(|| s["anyOf"].as_array()) {
            let ok = options.iter().any(|o| {
                let mut sub = Vec::new();
                self.check_at(o, value, &mut at.clone(), &mut sub, depth + 1);
                sub.iter().all(|i| i.severity < Severity::Error)
            });
            if !ok {
                push(
                    Severity::Error,
                    "matches none of the allowed shapes".into(),
                    at,
                );
            }
            return;
        }

        if let Some(members) = s["enum"].as_array() {
            let Some(text) = value.as_str() else {
                push(
                    Severity::Error,
                    format!("expected an enum string, got {}", kind(value)),
                    at,
                );
                return;
            };
            if !members.iter().any(|m| m.as_str() == Some(text)) {
                if r.nullable || r.has_default {
                    push(
                        Severity::Warning,
                        format!("unknown enum value {text:?}; Kotlin clients drop it"),
                        at,
                    );
                } else {
                    push(Severity::Error, format!("unknown enum value {text:?}"), at);
                }
            }
            return;
        }

        match s["type"].as_str() {
            Some("object") => {
                let Some(obj) = value.as_object() else {
                    push(
                        Severity::Error,
                        format!("expected an object, got {}", kind(value)),
                        at,
                    );
                    return;
                };
                // An object whose properties are all maps (ImageBlurHashes)
                // becomes `Map<Enum, Map<…>>` in the SDK: any key may be absent.
                let dictionary = s["properties"].as_object().is_some_and(|p| {
                    !p.is_empty()
                        && p.values().all(|v| {
                            let r = self.resolve(v).schema;
                            r["additionalProperties"].is_object() && r.get("properties").is_none()
                        })
                });
                if let Some(props) = s["properties"].as_object() {
                    for (name, prop) in props {
                        let len = at.len();
                        if !at.is_empty() {
                            at.push('.');
                        }
                        at.push_str(name);
                        match obj.get(name) {
                            Some(v) => self.check_at(prop, v, at, issues, depth + 1),
                            None => {
                                let pr = self.resolve(prop);
                                if !dictionary
                                    && !pr.nullable
                                    && !pr.has_default
                                    && !is_any(pr.schema)
                                {
                                    issues.push(Issue {
                                        severity: Severity::Error,
                                        at: at.clone(),
                                        message: "missing; the Kotlin SDK requires it".into(),
                                    });
                                }
                            }
                        }
                        at.truncate(len);
                    }
                }
                if let Some(extra) = s.get("additionalProperties").filter(|v| v.is_object()) {
                    for (k, v) in obj {
                        let len = at.len();
                        at.push_str(&format!("[{k:?}]"));
                        self.check_at(extra, v, at, issues, depth + 1);
                        at.truncate(len);
                    }
                }
            }
            Some("array") => {
                let Some(items) = value.as_array() else {
                    push(
                        Severity::Error,
                        format!("expected an array, got {}", kind(value)),
                        at,
                    );
                    return;
                };
                for (i, item) in items.iter().enumerate() {
                    let len = at.len();
                    at.push_str(&format!("[{i}]"));
                    self.check_at(&s["items"], item, at, issues, depth + 1);
                    at.truncate(len);
                }
            }
            Some("string") => {
                let Some(text) = value.as_str() else {
                    push(
                        Severity::Error,
                        format!("expected a string, got {}", kind(value)),
                        at,
                    );
                    return;
                };
                match s["format"].as_str() {
                    Some("uuid") if !kotlin_uuid_ok(text) => push(
                        Severity::Error,
                        format!("{text:?} is not a UUID the Kotlin SDK can parse"),
                        at,
                    ),
                    Some("date-time") if !date_time_has_zone(text) => push(
                        Severity::Warning,
                        format!("{text:?} has no time zone; Kotlin clients read it as year 1"),
                        at,
                    ),
                    _ => {}
                }
            }
            Some("integer") => {
                let Some(n) = value.as_i64() else {
                    push(
                        Severity::Error,
                        format!("expected an integer, got {}", kind(value)),
                        at,
                    );
                    return;
                };
                if s["format"].as_str() == Some("int32") && i32::try_from(n).is_err() {
                    push(
                        Severity::Error,
                        format!("{n} does not fit in a 32-bit integer"),
                        at,
                    );
                }
            }
            Some("number") if !value.is_number() => push(
                Severity::Error,
                format!("expected a number, got {}", kind(value)),
                at,
            ),
            Some("boolean") if !value.is_boolean() => push(
                Severity::Error,
                format!("expected true/false, got {}", kind(value)),
                at,
            ),
            _ => {}
        }
    }
}

struct Resolved<'a> {
    schema: &'a Value,
    nullable: bool,
    has_default: bool,
}

/// A schema with no type information (`{}`): the SDK maps it to `JsonElement`.
fn is_any(s: &Value) -> bool {
    s.as_object().is_some_and(|o| {
        !o.contains_key("type")
            && !o.contains_key("properties")
            && !o.contains_key("enum")
            && !o.contains_key("oneOf")
            && !o.contains_key("anyOf")
            && !o.contains_key("$ref")
    })
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn parse_template(t: &str) -> Vec<Seg> {
    t.trim_matches('/')
        .split('/')
        .map(|seg| match (seg.find('{'), seg.rfind('}')) {
            (Some(open), Some(close)) if open < close => Seg::Param {
                prefix: seg[..open].to_ascii_lowercase(),
                suffix: seg[close + 1..].to_ascii_lowercase(),
            },
            _ => Seg::Lit(seg.to_ascii_lowercase()),
        })
        .collect()
}

/// `org.jellyfin.sdk.model.serializer.toUUID`: 32 lowercase hex digits, or
/// any form `java.util.UUID.fromString` takes (dashed, either case).
pub fn kotlin_uuid_ok(s: &str) -> bool {
    let hex = |c: char| c.is_ascii_hexdigit();
    if s.len() == 32 {
        return s
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, 'a'..='f'));
    }
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, n)| g.len() == n && g.chars().all(hex))
}

/// `ZonedDateTime.parse` needs an offset or `Z`.
fn date_time_has_zone(s: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(s).is_ok()
}

/// Templates by operation, for coverage reporting.
pub fn coverage<'a>(
    spec: &'a Spec,
    hit: &HashMap<String, usize>,
) -> Vec<(&'a str, &'a str, usize)> {
    spec.ops
        .iter()
        .map(|op| {
            let key = format!("{} {}", op.method, op.template);
            (
                op.method.as_str(),
                op.template.as_str(),
                hit.get(&key).copied().unwrap_or(0),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_most_specific_template() {
        let spec = Spec::jellyfin();
        assert_eq!(
            spec.find("GET", "/Items/Latest").unwrap().template,
            "/Items/Latest"
        );
        assert_eq!(
            spec.find("GET", "/items/0123/images/primary")
                .unwrap()
                .template,
            "/Items/{itemId}/Images/{imageType}"
        );
        assert_eq!(
            spec.find("HEAD", "/Videos/abc/stream.mkv?static=true")
                .unwrap()
                .template,
            "/Videos/{itemId}/stream.{container}"
        );
        assert!(spec.find("GET", "/Nope/Never").is_none());
    }

    #[test]
    fn kotlin_rules() {
        let spec = Spec::jellyfin();
        let schema = json!({"$ref": "#/components/schemas/UserItemDataDto"});
        let ok = json!({
            "PlaybackPositionTicks": 0, "PlayCount": 0, "IsFavorite": false,
            "Played": false, "Key": "k", "ItemId": "0123456789abcdef0123456789abcdef"
        });
        assert!(
            spec.check(&schema, &ok).is_empty(),
            "{:?}",
            spec.check(&schema, &ok)
        );

        let mut missing = ok.clone();
        missing.as_object_mut().unwrap().remove("Key");
        let issues = spec.check(&schema, &missing);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].at, "Key");
        assert_eq!(issues[0].severity, Severity::Error);

        let mut upper = ok.clone();
        upper["ItemId"] = json!("0123456789ABCDEF0123456789ABCDEF");
        assert_eq!(spec.check(&schema, &upper)[0].severity, Severity::Error);
        upper["ItemId"] = json!("01234567-89AB-CDEF-0123-456789ABCDEF");
        assert!(spec.check(&schema, &upper).is_empty());

        let mut wrong = ok.clone();
        wrong["PlayCount"] = json!("3");
        assert_eq!(spec.check(&schema, &wrong)[0].severity, Severity::Error);
        wrong["PlayCount"] = json!(3_000_000_000_i64);
        assert_eq!(spec.check(&schema, &wrong)[0].severity, Severity::Error);

        let mut date = ok.clone();
        date["LastPlayedDate"] = json!("2024-01-01T00:00:00");
        assert_eq!(spec.check(&schema, &date)[0].severity, Severity::Warning);
        date["LastPlayedDate"] = json!("2024-01-01T00:00:00.0000000Z");
        assert!(spec.check(&schema, &date).is_empty());
    }

    #[test]
    fn enums() {
        let spec = Spec::jellyfin();
        let item = json!({"$ref": "#/components/schemas/BaseItemDto"});
        let base = json!({"Id": "0123456789abcdef0123456789abcdef", "Type": "Movie"});
        let issues = spec.check(&item, &base);
        assert!(
            issues
                .iter()
                .all(|i| i.severity == Severity::Error && i.message.starts_with("missing")),
            "{issues:?}"
        );
        let mut bad = base.clone();
        bad["Type"] = json!("Film");
        assert!(
            spec.check(&item, &bad)
                .iter()
                .any(|i| i.at == "Type" && i.message.contains("unknown enum"))
        );
    }
}
