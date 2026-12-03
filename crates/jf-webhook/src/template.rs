//! The plugin's Handlebars templates: base64 encoded, with its helpers
//! `if_equals`, `if_exist`, `url_encode`, `json_encode` and `link_to`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use base64::Engine;
use handlebars::{
    Context, Handlebars, Helper, HelperDef, HelperResult, JsonRender, Output, RenderContext,
    RenderError, Renderable, ScopedJson,
};

/// Decode a stored template; an empty or broken one renders nothing.
#[must_use]
pub fn decode(b64: Option<&str>) -> String {
    let Some(s) = b64.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default()
}

fn registry() -> &'static Handlebars<'static> {
    static R: OnceLock<Handlebars<'static>> = OnceLock::new();
    R.get_or_init(|| {
        let mut h = Handlebars::new();
        // Values are already escaped for JSON where the plugin escapes
        // them; templates write bodies, not HTML.
        h.register_escape_fn(handlebars::no_escape);
        h.register_helper("if_equals", Box::new(IfEquals));
        h.register_helper("if_exist", Box::new(IfExist));
        h.register_helper("url_encode", Box::new(UrlEncode));
        h.register_helper("json_encode", Box::new(JsonEncode));
        h.register_helper("link_to", Box::new(LinkTo));
        h
    })
}

/// Render a template against an event's values (as text).
///
/// # Errors
/// If the template doesn't parse or a helper is misused.
pub fn render(
    template: &str,
    data: &BTreeMap<String, serde_json::Value>,
) -> Result<String, RenderError> {
    registry().render_template(template, data)
}

/// A helper argument as text; missing values are `None`.
fn arg(h: &Helper<'_>, i: usize) -> Option<String> {
    let p = h.param(i)?;
    if p.is_value_missing() || p.value().is_null() {
        return None;
    }
    Some(p.value().render())
}

fn branch<'reg, 'rc>(
    h: &Helper<'rc>,
    r: &'reg Handlebars<'reg>,
    ctx: &'rc Context,
    rc: &mut RenderContext<'reg, 'rc>,
    out: &mut dyn Output,
    yes: bool,
) -> HelperResult {
    let t = if yes { h.template() } else { h.inverse() };
    match t {
        Some(t) => t.render(r, ctx, rc, out),
        None => Ok(()),
    }
}

struct IfEquals;
impl HelperDef for IfEquals {
    fn call<'reg: 'rc, 'rc>(
        &self,
        h: &Helper<'rc>,
        r: &'reg Handlebars<'reg>,
        ctx: &'rc Context,
        rc: &mut RenderContext<'reg, 'rc>,
        out: &mut dyn Output,
    ) -> HelperResult {
        let (a, b) = (arg(h, 0), arg(h, 1));
        let yes = match (&a, &b) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            (None, None) => true,
            _ => false,
        };
        branch(h, r, ctx, rc, out, yes)
    }
}

struct IfExist;
impl HelperDef for IfExist {
    fn call<'reg: 'rc, 'rc>(
        &self,
        h: &Helper<'rc>,
        r: &'reg Handlebars<'reg>,
        ctx: &'rc Context,
        rc: &mut RenderContext<'reg, 'rc>,
        out: &mut dyn Output,
    ) -> HelperResult {
        let yes = arg(h, 0).is_some_and(|s| !s.is_empty());
        branch(h, r, ctx, rc, out, yes)
    }
}

struct UrlEncode;
impl HelperDef for UrlEncode {
    fn call_inner<'reg: 'rc, 'rc>(
        &self,
        h: &Helper<'rc>,
        _: &'reg Handlebars<'reg>,
        _: &'rc Context,
        _: &mut RenderContext<'reg, 'rc>,
    ) -> Result<ScopedJson<'rc>, RenderError> {
        let s = arg(h, 0).unwrap_or_default();
        // .NET's HttpUtility.UrlEncode: spaces become '+'.
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            match b {
                b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'_'
                | b'.'
                | b'!'
                | b'*'
                | b'('
                | b')' => out.push(char::from(b)),
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{b:02x}")),
            }
        }
        Ok(ScopedJson::Derived(out.into()))
    }
}

struct JsonEncode;
impl HelperDef for JsonEncode {
    fn call_inner<'reg: 'rc, 'rc>(
        &self,
        h: &Helper<'rc>,
        _: &'reg Handlebars<'reg>,
        _: &'rc Context,
        _: &mut RenderContext<'reg, 'rc>,
    ) -> Result<ScopedJson<'rc>, RenderError> {
        let s = arg(h, 0).unwrap_or_default();
        let quoted = serde_json::to_string(&s).unwrap_or_default();
        let inner = quoted
            .strip_prefix('"')
            .and_then(|q| q.strip_suffix('"'))
            .unwrap_or_default()
            .to_owned();
        Ok(ScopedJson::Derived(inner.into()))
    }
}

struct LinkTo;
impl HelperDef for LinkTo {
    fn call_inner<'reg: 'rc, 'rc>(
        &self,
        h: &Helper<'rc>,
        _: &'reg Handlebars<'reg>,
        ctx: &'rc Context,
        _: &mut RenderContext<'reg, 'rc>,
    ) -> Result<ScopedJson<'rc>, RenderError> {
        let url = h
            .hash_get("url")
            .map(|v| v.value().render())
            .unwrap_or_default();
        let text = h
            .hash_get("text")
            .map(|v| v.value().render())
            .or_else(|| ctx.data().get("text").map(JsonRender::render))
            .unwrap_or_default();
        Ok(ScopedJson::Derived(
            format!("<a href='{url}'>{text}</a>").into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(pairs: &[(&str, &str)]) -> BTreeMap<String, serde_json::Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).into()))
            .collect()
    }

    #[test]
    fn renders_plugin_templates() {
        let d = data(&[
            ("Name", "Alien"),
            ("ItemType", "Movie"),
            ("Year", "1979"),
            (
                "Overview",
                "In space, \\\"nobody\\\" can hear you scream & run",
            ),
        ]);
        let t = r#"{"content": "{{Name}}{{#if_exist Year}} ({{Year}}){{/if_exist}}{{#if_equals ItemType 'movie'}} [film]{{else}} [other]{{/if_equals}}", "o": "{{Overview}}", "missing": "{{Nope}}"}"#;
        let out = render(t, &d).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["content"], "Alien (1979) [film]");
        assert_eq!(v["o"], "In space, \"nobody\" can hear you scream & run");
        assert_eq!(v["missing"], "");
        let out = render(
            "{{url_encode Name}} {{json_encode Overview}}",
            &data(&[("Name", "A b&c"), ("Overview", "line\nbreak")]),
        )
        .unwrap();
        assert_eq!(out, "A+b%26c line\\nbreak");
        let out = render(
            "{{link_to text=Name url=ServerUrl}}",
            &data(&[("Name", "Alien"), ("ServerUrl", "http://x")]),
        )
        .unwrap();
        assert_eq!(out, "<a href='http://x'>Alien</a>");
        let mut d = data(&[]);
        d.insert("IsPaused".into(), false.into());
        let out = render(
            "{{#if IsPaused}}paused{{else}}playing{{/if}} {{#if_equals IsPaused 'False'}}f{{/if_equals}}",
            &d,
        )
        .unwrap();
        assert_eq!(out, "playing f");
    }

    #[test]
    fn decodes_base64() {
        assert_eq!(decode(Some("e3tOYW1lfX0=")), "{{Name}}");
        assert_eq!(decode(Some("not base64!")), "");
        assert_eq!(decode(None), "");
    }
}
