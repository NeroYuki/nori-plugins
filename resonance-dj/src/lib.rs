//! Resonance DJ: fills a running queue and starts one after its end with similar songs from the open
//! Subsonic server. Both deciders ask the same bounded, signed `resonanceSimilar` call, leave out songs
//! already in the queue's tail, and answer none when the server has nothing usable. The plugin never
//! touches playback processing, timers or hooks, and never returns a provider's external song.
//!
//! A compact switch on the devices sheet (**Playing on**) turns both deciders off. Off answers none and
//! never reaches the server. A per-artist cap row bounds the server's answer from 1 to 20.

use nori_plugin_sdk::types::{Song, Value};
use nori_plugin_sdk::{rows, subsonic, Category, Deciders, Manifest, Permission, Place, Row, RowKind};

/// The most recommendations asked of the server. Nori's own autofill count is used when it is smaller.
const COUNT: u32 = 15;
const MAX_PER_ARTIST_MIN: u32 = 1;
const MAX_PER_ARTIST_MAX: u32 = 20;
const DEFAULT_MAX_PER_ARTIST: u32 = 2;
const ARCHIVE_COUNT: u32 = 0;

/// The rows: the switch and the artist cap, both on the plugin's page and the devices sheet.
const ENABLED: &str = "enabled";
const MAX_PER_ARTIST: &str = "max_per_artist";

/// What the rows say when a decider runs. They are read each time, never cached in the plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Config {
    enabled: bool,
    max_per_artist: u32,
}

impl Config {
    #[cfg(test)]
    const fn new(enabled: bool, max_per_artist: u32) -> Config {
        Config { enabled, max_per_artist }
    }
}

/// A row's number, inside its bounds; `default` when the row has no number.
fn bounded(value: Option<Value>, min: u32, max: u32, default: u32) -> u32 {
    match value {
        Some(Value::Level(v)) if v.is_finite() => (v.round() as i64).clamp(min as i64, max as i64) as u32,
        _ => default,
    }
}

fn config() -> Config {
    Config {
        enabled: matches!(rows::get(ENABLED), Some(Value::Switch(true))),
        max_per_artist: bounded(rows::get(MAX_PER_ARTIST), MAX_PER_ARTIST_MIN, MAX_PER_ARTIST_MAX, DEFAULT_MAX_PER_ARTIST),
    }
}

/// What the plugin asks of the server, behind a trait so unit tests answer it.
trait Host {
    fn config(&self) -> Config;
    fn similar(&self, id: &str, count: u32, max_per_artist: u32) -> Result<Vec<u8>, String>;
}

#[derive(Default)]
struct Nori;

impl Host for Nori {
    fn config(&self) -> Config {
        config()
    }

    fn similar(&self, id: &str, count: u32, max_per_artist: u32) -> Result<Vec<u8>, String> {
        let params = vec![
            ("id".to_string(), id.to_string()),
            ("count".to_string(), count.to_string()),
            ("maxPerArtist".to_string(), max_per_artist.to_string()),
            ("archiveCount".to_string(), ARCHIVE_COUNT.to_string()),
        ];
        subsonic::call("resonanceSimilar", &params).map_err(|e| e.detail)
    }
}

/// The `ids` of an OK Subsonic answer.
fn parse_ids(body: &[u8]) -> Option<Vec<String>> {
    let root: serde_json::Value = serde_json::from_slice(body).ok()?;
    let response = root.get("subsonic-response")?;
    if response.get("status")?.as_str()? != "ok" {
        return None;
    }
    let ids = response.get("nori")?.get("ids")?.as_array()?;
    Some(ids.iter().filter_map(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string).collect())
}

fn local_id(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    !id.trim().is_empty() && !lower.starts_with("ext-")
        && !lower.starts_with("inst:") && !lower.starts_with("resonance-inst:")
}

/// The seed is the last song in the tail that the server can recommend from.
fn seed(tail: &[Song]) -> Option<&Song> {
    tail.iter().rev().find(|s| !s.external && local_id(&s.id))
}

/// Recommendations for `seed`: local, not in `exclude`, once each, at most `want`.
///
/// A switch that is off is answered before the request, so turning the plugin off costs no server call.
fn recommendations(host: &dyn Host, seed: &str, exclude: &[String], want: u32) -> Option<Vec<String>> {
    let config = host.config();
    if !config.enabled {
        return None;
    }
    let want = want.clamp(1, COUNT);
    let body = host.similar(seed, want, config.max_per_artist).ok()?;
    let ids = parse_ids(&body)?;
    let mut kept: Vec<String> = Vec::new();
    for id in ids {
        if !local_id(&id) || exclude.iter().any(|s| s == &id) || kept.iter().any(|s| s == &id) {
            continue;
        }
        kept.push(id);
        if kept.len() == want as usize {
            break;
        }
    }
    (!kept.is_empty()).then_some(kept)
}

/// What autofill adds after the queue's tail. Nori's count is used up to the plugin's cap of 15.
fn autofill(host: &dyn Host, tail: &[Song], count: u32) -> Option<Vec<String>> {
    if !host.config().enabled {
        return None;
    }
    let seed = seed(tail)?;
    let exclude: Vec<String> = tail.iter().map(|s| s.id.clone()).collect();
    let want = if count == 0 { COUNT } else { count.min(COUNT) };
    recommendations(host, &seed.id, &exclude, want)
}

/// What starts playing after the queue has ended.
fn queue_ended(host: &dyn Host, last: Option<&Song>) -> Option<Vec<String>> {
    if !host.config().enabled {
        return None;
    }
    let last = last.filter(|s| !s.external && local_id(&s.id))?;
    recommendations(host, &last.id, std::slice::from_ref(&last.id), COUNT)
}

#[derive(Default)]
struct ResonanceDj;

impl Deciders for ResonanceDj {
    fn autofill(&mut self, queue_tail: Vec<Song>, _nori: Vec<String>, count: u32) -> Option<Vec<String>> {
        autofill(&Nori, &queue_tail, count)
    }

    fn queue_ended(&mut self, last: Option<Song>) -> Option<Vec<String>> {
        queue_ended(&Nori, last.as_ref())
    }
}

/// The switch and the cap. `Place::Devices` shows the same rows on the devices sheet.
const ROWS: &[Row] = &[
    Row::new("note", RowKind::Note),
    Row::switch(ENABLED, true).hint("enabled_hint"),
    Row::level(MAX_PER_ARTIST, MAX_PER_ARTIST_MIN as f64, MAX_PER_ARTIST_MAX as f64, 1.0, DEFAULT_MAX_PER_ARTIST as f64).hint("artist_hint"),
];

const MANIFEST: Manifest = Manifest {
    rows: ROWS,
    places: &[Place::Devices],
    permissions: &[Permission::Subsonic],
    category: Category::Playback,
    ..Manifest::new("fm.nori.personal.resonance-dj")
};

nori_plugin_sdk::plugin!(ResonanceDj, MANIFEST, deciders);

#[cfg(test)]
mod tests {
    use super::*;
    use nori_plugin_sdk::types::Explicit;
    use std::cell::{Cell, RefCell};

    fn song(id: &str, external: bool) -> Song {
        Song {
            id: id.into(),
            title: "One".into(),
            artist: "Ada".into(),
            artist_id: None,
            artists: Vec::new(),
            album: "First".into(),
            album_id: None,
            cover: None,
            duration: 120,
            track: 1,
            disc: 1,
            year: 2024,
            genre: None,
            starred: false,
            external,
            explicit: Explicit::Unknown,
            replay_gain: None,
            bpm: 0,
            rating: 0,
        }
    }

    fn answer(ids: &[&str]) -> Vec<u8> {
        format!(r#"{{"subsonic-response":{{"status":"ok","nori":{{"ids":[{}]}}}}}}"#, ids.iter().map(|id| format!("\"{id}\"")).collect::<Vec<_>>().join(","))
            .into_bytes()
    }

    struct FakeHost {
        config: Cell<Config>,
        body: Result<Vec<u8>, String>,
        calls: RefCell<Vec<(String, u32, u32)>>,
    }

    impl FakeHost {
        fn with(ids: &[&str]) -> FakeHost {
            FakeHost { config: Cell::new(Config::new(true, DEFAULT_MAX_PER_ARTIST)), body: Ok(answer(ids)), calls: Default::default() }
        }

        fn config(self, config: Config) -> FakeHost {
            self.config.set(config);
            self
        }
    }

    impl Host for FakeHost {
        fn config(&self) -> Config {
            self.config.get()
        }

        fn similar(&self, id: &str, count: u32, max_per_artist: u32) -> Result<Vec<u8>, String> {
            self.calls.borrow_mut().push((id.to_string(), count, max_per_artist));
            self.body.clone()
        }
    }

    #[test]
    fn the_rows_are_an_enabled_switch_and_a_bounded_artist_cap() {
        let enabled = ROWS.iter().find(|row| row.id == ENABLED).unwrap();
        assert!(matches!(enabled.kind, RowKind::Switch));
        assert_eq!(enabled.default, Some(1.0));

        let cap = ROWS.iter().find(|row| row.id == MAX_PER_ARTIST).unwrap();
        assert!(matches!(cap.kind, RowKind::Level));
        assert_eq!(cap.min, Some(MAX_PER_ARTIST_MIN as f64));
        assert_eq!(cap.max, Some(MAX_PER_ARTIST_MAX as f64));
        assert_eq!(cap.step, Some(1.0));
        assert_eq!(cap.default, Some(DEFAULT_MAX_PER_ARTIST as f64));

        assert!(matches!(MANIFEST.places, [Place::Devices]));
    }

    #[test]
    fn artist_cap_numbers_stay_inside_their_bounds() {
        assert_eq!(bounded(Some(Value::Level(0.0)), MAX_PER_ARTIST_MIN, MAX_PER_ARTIST_MAX, DEFAULT_MAX_PER_ARTIST), MAX_PER_ARTIST_MIN);
        assert_eq!(bounded(Some(Value::Level(99.0)), MAX_PER_ARTIST_MIN, MAX_PER_ARTIST_MAX, DEFAULT_MAX_PER_ARTIST), MAX_PER_ARTIST_MAX);
        assert_eq!(bounded(Some(Value::Level(6.4)), MAX_PER_ARTIST_MIN, MAX_PER_ARTIST_MAX, DEFAULT_MAX_PER_ARTIST), 6);
        assert_eq!(bounded(Some(Value::Level(f64::NAN)), MAX_PER_ARTIST_MIN, MAX_PER_ARTIST_MAX, DEFAULT_MAX_PER_ARTIST), DEFAULT_MAX_PER_ARTIST);
        assert_eq!(bounded(None, MAX_PER_ARTIST_MIN, MAX_PER_ARTIST_MAX, DEFAULT_MAX_PER_ARTIST), DEFAULT_MAX_PER_ARTIST);
    }

    #[test]
    fn ids_come_from_the_nori_object_of_an_ok_answer() {
        assert_eq!(parse_ids(&answer(&["s2", "s3"])).unwrap(), vec!["s2", "s3"]);
        assert!(parse_ids(br#"{"subsonic-response":{"status":"failed"}}"#).is_none());
        assert!(parse_ids(b"{}").is_none());
    }

    #[test]
    fn the_seed_is_the_last_local_tail_song() {
        let tail = vec![song("s1", false), song("ext-a", true), song("", false)];
        assert_eq!(seed(&tail).map(|s| s.id.as_str()), Some("s1"));
        assert!(seed(&[song("ext-a", true)]).is_none());
        assert!(seed(&[]).is_none());
    }

    #[test]
    fn autofill_asks_from_the_tail_and_leaves_the_tail_out() {
        let host = FakeHost::with(&["s2", "s1", "ext-a", "s2", "s3", "s4"]);
        let tail = vec![song("s1", false)];
        assert_eq!(autofill(&host, &tail, 2), Some(vec!["s2".into(), "s3".into()]));
        assert_eq!(*host.calls.borrow(), vec![("s1".to_string(), 2, DEFAULT_MAX_PER_ARTIST)]);
    }

    #[test]
    fn the_native_count_is_capped_and_the_row_sets_the_artist_cap() {
        let host = FakeHost::with(&["s2"]).config(Config::new(true, 7));
        assert_eq!(autofill(&host, &[song("s1", false)], 40), Some(vec!["s2".into()]));
        assert_eq!(queue_ended(&host, Some(&song("s1", false))), Some(vec!["s2".into()]));
        assert_eq!(*host.calls.borrow(), vec![("s1".to_string(), COUNT, 7), ("s1".to_string(), COUNT, 7)]);

        let no_count = FakeHost::with(&["s2"]);
        assert!(autofill(&no_count, &[song("s1", false)], 0).is_some());
        assert_eq!(*no_count.calls.borrow(), vec![("s1".to_string(), COUNT, DEFAULT_MAX_PER_ARTIST)]);

        let small = FakeHost::with(&["s2"]);
        assert!(autofill(&small, &[song("s1", false)], 4).is_some());
        assert_eq!(*small.calls.borrow(), vec![("s1".to_string(), 4, DEFAULT_MAX_PER_ARTIST)]);
    }

    #[test]
    fn a_switch_that_is_off_answers_none_and_never_calls_the_server() {
        let host = FakeHost::with(&["s2"]).config(Config::new(false, 2));
        assert_eq!(autofill(&host, &[song("s1", false)], 5), None);
        assert_eq!(queue_ended(&host, Some(&song("s1", false))), None);
        assert!(host.calls.borrow().is_empty());
    }

    #[test]
    fn autofill_falls_back_to_none_without_a_seed_or_an_answer() {
        let host = FakeHost::with(&["s2"]);
        assert_eq!(autofill(&host, &[song("ext-a", true)], 5), None);
        assert_eq!(autofill(&host, &[], 5), None);

        let broken = FakeHost { config: Cell::new(Config::new(true, 2)), body: Err("offline".into()), calls: Default::default() };
        assert_eq!(autofill(&broken, &[song("s1", false)], 5), None);

        let refused = FakeHost { config: Cell::new(Config::new(true, 2)), body: Ok(br#"{"subsonic-response":{"status":"failed"}}"#.to_vec()), calls: Default::default() };
        assert_eq!(autofill(&refused, &[song("s1", false)], 5), None);
    }

    #[test]
    fn queue_ended_uses_the_last_song_and_leaves_out_external_songs() {
        let host = FakeHost::with(&["s2", "s1", "ext-b", "s3"]);
        assert_eq!(queue_ended(&host, Some(&song("s1", false))), Some(vec!["s2".into(), "s3".into()]));
        assert_eq!(*host.calls.borrow(), vec![("s1".to_string(), COUNT, DEFAULT_MAX_PER_ARTIST)]);
        assert_eq!(queue_ended(&host, Some(&song("ext-b", true))), None);
        assert_eq!(queue_ended(&host, None), None);
    }

    #[test]
    fn derived_and_external_ids_are_refused_without_regard_to_case() {
        let host = FakeHost::with(&["EXT-one", "inst:two", "RESONANCE-INST:three", "local"]);
        assert_eq!(recommendations(&host, "seed", &[], 15), Some(vec!["local".into()]));
        let host = FakeHost::with(&["local"]);
        let tail = [song("EXT-one", false), song("INST:two", false)];
        assert_eq!(autofill(&host, &tail, 15), None);
        assert!(host.calls.borrow().is_empty());
    }

    #[test]
    fn external_recommendations_are_never_returned() {
        let host = FakeHost::with(&["ext-a", "ext-b"]);
        assert_eq!(autofill(&host, &[song("s1", false)], 5), None);
        assert_eq!(queue_ended(&host, Some(&song("s1", false))), None);
    }
}
