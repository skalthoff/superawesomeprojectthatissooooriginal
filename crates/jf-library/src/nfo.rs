//! Kodi-style `.nfo` metadata files, as upstream's NFO parsers read them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use jf_core::item::ItemKind;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

/// A credited person.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Person {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Jellyfin `PersonKind`: `Actor`, `Director`, `Writer`, ...
    #[serde(rename = "Type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

/// What an NFO file says about an item.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalMetadata {
    pub title: Option<String>,
    pub original_title: Option<String>,
    pub sort_title: Option<String>,
    pub year: Option<i32>,
    pub premiere_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub overview: Option<String>,
    pub tagline: Option<String>,
    pub official_rating: Option<String>,
    pub community_rating: Option<f64>,
    pub critic_rating: Option<f64>,
    /// Minutes.
    pub runtime_minutes: Option<i32>,
    pub genres: Vec<String>,
    pub studios: Vec<String>,
    pub tags: Vec<String>,
    pub countries: Vec<String>,
    pub people: Vec<Person>,
    /// Provider name (`Imdb`, `Tmdb`, `Tvdb`, ...) to id.
    pub provider_ids: BTreeMap<String, String>,
    pub collection: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_number_end: Option<i32>,
    pub status: Option<String>,
    /// `<lockdata>true</lockdata>`: don't overwrite from the internet.
    pub locked: bool,
}

/// The NFO file for an item, if one exists. A movie sharing its folder
/// with other movies (`in_mixed_folder`) never claims `movie.nfo`.
#[must_use]
pub fn find_nfo(
    kind: ItemKind,
    path: &Path,
    path_is_dir: bool,
    in_mixed_folder: bool,
) -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = match kind {
        ItemKind::Series => vec![path.join("tvshow.nfo")],
        ItemKind::Season => vec![path.join("season.nfo")],
        _ if path_is_dir => vec![
            path.join("VIDEO_TS").join("VIDEO_TS.nfo"),
            path.join("movie.nfo"),
            path.join(format!(
                "{}.nfo",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
            )),
        ],
        ItemKind::Movie | ItemKind::Video => {
            let mut v = vec![path.with_extension("nfo")];
            if let Some(dir) = path.parent().filter(|_| !in_mixed_folder) {
                v.push(dir.join("movie.nfo"));
            }
            v
        }
        _ => vec![path.with_extension("nfo")],
    };
    candidates.into_iter().find(|p| p.is_file())
}

/// A minimal element tree, enough for NFO files.
#[derive(Debug, Default)]
struct Node {
    name: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<Node>,
}

impl Node {
    fn child(&self, name: &str) -> Option<&Node> {
        self.children
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.children
            .iter()
            .filter(move |c| c.name.eq_ignore_ascii_case(name))
    }

    fn text_of(&self, name: &str) -> Option<String> {
        self.child(name)
            .map(|c| c.text.trim().to_owned())
            .filter(|t| !t.is_empty())
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn parse_tree(xml: &str) -> Option<Node> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<Node> = vec![Node::default()];
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let mut n = Node {
                    name: String::from_utf8_lossy(e.local_name().as_ref()).into_owned(),
                    ..Node::default()
                };
                for a in e.attributes().flatten() {
                    n.attrs.push((
                        String::from_utf8_lossy(a.key.local_name().as_ref()).into_owned(),
                        a.unescape_value()
                            .map(|v| v.into_owned())
                            .unwrap_or_default(),
                    ));
                }
                stack.push(n);
            }
            Ok(Event::Empty(e)) => {
                let mut n = Node {
                    name: String::from_utf8_lossy(e.local_name().as_ref()).into_owned(),
                    ..Node::default()
                };
                for a in e.attributes().flatten() {
                    n.attrs.push((
                        String::from_utf8_lossy(a.key.local_name().as_ref()).into_owned(),
                        a.unescape_value()
                            .map(|v| v.into_owned())
                            .unwrap_or_default(),
                    ));
                }
                stack.last_mut()?.children.push(n);
            }
            Ok(Event::Text(t)) => {
                if let Ok(s) = t.unescape() {
                    stack.last_mut()?.text.push_str(&s);
                }
            }
            Ok(Event::CData(t)) => {
                stack
                    .last_mut()?
                    .text
                    .push_str(&String::from_utf8_lossy(&t.into_inner()));
            }
            Ok(Event::End(_)) => {
                let n = stack.pop()?;
                stack.last_mut()?.children.push(n);
                if stack.len() == 1 {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            // Many NFO files carry a URL or junk after the root element.
            Err(_) => break,
            Ok(_) => {}
        }
    }
    let mut root = stack.into_iter().next()?;
    root.children.pop()
}

fn date(s: &str) -> Option<NaiveDate> {
    let s = s.trim();
    NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d").ok()
}

fn number<T: std::str::FromStr>(s: &str) -> Option<T> {
    s.trim().parse().ok()
}

fn provider_name(t: &str) -> String {
    match t.to_ascii_lowercase().as_str() {
        "imdb" => "Imdb".into(),
        "tmdb" | "themoviedb" => "Tmdb".into(),
        "tvdb" | "thetvdb" => "Tvdb".into(),
        "tvmaze" => "TvMaze".into(),
        "tmdbcollection" => "TmdbCollection".into(),
        "musicbrainzalbum" => "MusicBrainzAlbum".into(),
        "anidb" => "AniDB".into(),
        other => {
            let mut c = other.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        }
    }
}

/// Read an NFO file. Returns `None` if it can't be read or holds no XML.
#[must_use]
pub fn read_nfo(path: &Path) -> Option<LocalMetadata> {
    let text = std::fs::read_to_string(path).ok()?;
    parse_nfo(&text)
}

/// Parse NFO text.
#[must_use]
pub fn parse_nfo(text: &str) -> Option<LocalMetadata> {
    let root = parse_tree(text)?;
    let mut m = LocalMetadata {
        title: root.text_of("title"),
        original_title: root.text_of("originaltitle"),
        sort_title: root.text_of("sorttitle"),
        year: root
            .text_of("year")
            .and_then(|y| number(&y))
            .filter(|y: &i32| *y > 1800),
        premiere_date: ["premiered", "releasedate", "aired"]
            .iter()
            .find_map(|t| root.text_of(t).and_then(|d| date(&d))),
        end_date: root.text_of("enddate").and_then(|d| date(&d)),
        overview: root.text_of("plot").or_else(|| root.text_of("outline")),
        tagline: root.text_of("tagline"),
        official_rating: root
            .text_of("mpaa")
            .or_else(|| root.text_of("certification"))
            .map(|r| r.trim_start_matches("Rated ").to_owned()),
        critic_rating: root.text_of("criticrating").and_then(|r| number(&r)),
        runtime_minutes: root
            .text_of("runtime")
            .and_then(|r| number(r.split_whitespace().next().unwrap_or_default())),
        status: root.text_of("status"),
        season_number: root.text_of("season").and_then(|n| number(&n)),
        episode_number: root.text_of("episode").and_then(|n| number(&n)),
        episode_number_end: root.text_of("episodenumberend").and_then(|n| number(&n)),
        locked: root
            .text_of("lockdata")
            .is_some_and(|v| v.eq_ignore_ascii_case("true")),
        ..LocalMetadata::default()
    };

    // Ratings: <rating>7.5</rating>, or <ratings><rating default="true">
    // <value>7.5</value></rating></ratings>.
    m.community_rating = root
        .text_of("rating")
        .and_then(|r| number::<f64>(&r.replace(',', ".")))
        .or_else(|| {
            let ratings = root.child("ratings")?;
            let all: Vec<&Node> = ratings.children_named("rating").collect();
            let pick = all
                .iter()
                .find(|r| r.attr("default") == Some("true"))
                .or_else(|| all.first())?;
            pick.text_of("value").and_then(|v| number(&v))
        })
        .filter(|r| *r > 0.0);

    let list = |name: &str| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for n in root.children_named(name) {
            for part in n.text.split(['/', '|']) {
                let p = part.trim();
                if !p.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(p)) {
                    out.push(p.to_owned());
                }
            }
        }
        out
    };
    m.genres = list("genre");
    m.studios = list("studio");
    m.tags = list("tag");
    m.countries = list("country");

    for (tag, kind) in [
        ("director", "Director"),
        ("credits", "Writer"),
        ("writer", "Writer"),
        ("producer", "Producer"),
        ("composer", "Composer"),
    ] {
        for n in root.children_named(tag) {
            let name = n.text.trim();
            if !name.is_empty() && !m.people.iter().any(|p| p.name == name && p.kind == kind) {
                m.people.push(Person {
                    name: name.to_owned(),
                    kind: kind.to_owned(),
                    ..Person::default()
                });
            }
        }
    }
    for a in root.children_named("actor") {
        let Some(name) = a.text_of("name") else {
            continue;
        };
        m.people.push(Person {
            name,
            role: a.text_of("role"),
            kind: a.text_of("type").unwrap_or_else(|| "Actor".to_owned()),
            sort_order: a.text_of("order").and_then(|o| number(&o)),
            image_url: a.text_of("thumb"),
        });
    }

    for u in root.children_named("uniqueid") {
        let value = u.text.trim();
        if value.is_empty() {
            continue;
        }
        let t = u.attr("type").unwrap_or("imdb");
        m.provider_ids.insert(provider_name(t), value.to_owned());
    }
    for (tag, provider) in [
        ("imdbid", "Imdb"),
        ("imdb_id", "Imdb"),
        ("tmdbid", "Tmdb"),
        ("tvdbid", "Tvdb"),
        ("tvmazeid", "TvMaze"),
        ("collectionnumber", "TmdbCollection"),
    ] {
        if let Some(v) = root.text_of(tag) {
            m.provider_ids.entry(provider.to_owned()).or_insert(v);
        }
    }
    if let Some(id) = root.text_of("id")
        && !m.provider_ids.contains_key("Imdb")
        && id.starts_with("tt")
    {
        m.provider_ids.insert("Imdb".into(), id);
    }
    if let Some(set) = root.child("set") {
        m.collection = set.text_of("name").or_else(|| {
            let t = set.text.trim();
            (!t.is_empty()).then(|| t.to_owned())
        });
        if let Some(id) = set.attr("tmdbcolid") {
            m.provider_ids
                .entry("TmdbCollection".into())
                .or_insert_with(|| id.to_owned());
        }
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movie_nfo() {
        let m = parse_nfo(
            r#"<?xml version="1.0" encoding="utf-8" standalone="yes"?>
<movie>
  <plot><![CDATA[In space, no one can hear you scream.]]></plot>
  <lockdata>false</lockdata>
  <title>Alien</title>
  <originaltitle>Alien</originaltitle>
  <director>Ridley Scott</director>
  <credits>Dan O'Bannon</credits>
  <rating>8.5</rating>
  <year>1979</year>
  <mpaa>R</mpaa>
  <imdbid>tt0078748</imdbid>
  <tmdbid>348</tmdbid>
  <premiered>1979-05-25</premiered>
  <runtime>117</runtime>
  <genre>Horror</genre>
  <genre>Science Fiction / Horror</genre>
  <studio>20th Century Fox</studio>
  <set><name>Alien Collection</name></set>
  <actor><name>Sigourney Weaver</name><role>Ripley</role><type>Actor</type><order>0</order></actor>
  <uniqueid type="tmdb" default="true">348</uniqueid>
</movie>
https://www.themoviedb.org/movie/348"#,
        )
        .unwrap();
        assert_eq!(m.title.as_deref(), Some("Alien"));
        assert_eq!(m.year, Some(1979));
        assert_eq!(m.premiere_date, NaiveDate::from_ymd_opt(1979, 5, 25));
        assert_eq!(
            m.overview.as_deref(),
            Some("In space, no one can hear you scream.")
        );
        assert_eq!(m.community_rating, Some(8.5));
        assert_eq!(m.runtime_minutes, Some(117));
        assert_eq!(m.genres, ["Horror", "Science Fiction"]);
        assert_eq!(
            m.provider_ids.get("Imdb").map(String::as_str),
            Some("tt0078748")
        );
        assert_eq!(m.provider_ids.get("Tmdb").map(String::as_str), Some("348"));
        assert_eq!(m.collection.as_deref(), Some("Alien Collection"));
        assert_eq!(m.people.len(), 3);
        assert_eq!(m.people[2].role.as_deref(), Some("Ripley"));
        assert!(!m.locked);
    }

    #[test]
    fn episode_nfo_with_ratings_block() {
        let m = parse_nfo(
            r#"<episodedetails><title>Pilot</title><season>1</season><episode>1</episode>
<aired>2008-01-20</aired><ratings><rating name="tvdb" default="true"><value>8.1</value></rating></ratings>
<uniqueid type="tvdb">349232</uniqueid></episodedetails>"#,
        )
        .unwrap();
        assert_eq!((m.season_number, m.episode_number), (Some(1), Some(1)));
        assert_eq!(m.community_rating, Some(8.1));
        assert_eq!(m.premiere_date, NaiveDate::from_ymd_opt(2008, 1, 20));
        assert_eq!(
            m.provider_ids.get("Tvdb").map(String::as_str),
            Some("349232")
        );
    }

    #[test]
    fn junk_is_not_metadata() {
        assert_eq!(parse_nfo("https://www.imdb.com/title/tt0078748/"), None);
    }
}
