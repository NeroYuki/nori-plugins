//! Resonance companion: similar songs and a path from what plays now, from a song's menu. All of it is
//! asked of the open Subsonic server through nori's signed `subsonic` call; the plugin never sees the
//! server's credentials. Recommendations that belong to a provider outside Subsonic are never queued.

use nori_plugin_sdk::types::{Item, Song, Value};
use nori_plugin_sdk::{log, notices, rows, session, store, subsonic, Category, Glyph, ItemKind, Manifest, MenuAction, Permission, Row, RowKind, Slots};

/// The defaults and bounds of the rows the user sets.
const DEFAULT_COUNT: u32 = 20;
const COUNT_MIN: u32 = 1;
const COUNT_MAX: u32 = 100;
const DEFAULT_MAX_PER_ARTIST: u32 = 2;
const ARTIST_MIN: u32 = 1;
const ARTIST_MAX: u32 = 20;
const DEFAULT_ARCHIVE_COUNT: u32 = 0;
const DEFAULT_PATH_COUNT: u32 = 12;
const PATH_MIN: u32 = 2;
const PATH_MAX: u32 = 20;

/// The alchemy seed lists, kept against the open profile and never across a profile change.
const ALCHEMY_PROFILE: &str = "alchemy_profile";
const ALCHEMY_SEEDS: &str = "alchemy_seeds";
const ALCHEMY_SUBTRACTS: &str = "alchemy_subtracts";
const MAX_SEEDS: usize = 5;
const MIN_SEEDS: usize = 2;

/// The rows' ids.
const SETTINGS: &str = "settings";
const COUNT: &str = "count";
const MAX_PER_ARTIST: &str = "max_per_artist";
const ARCHIVE_COUNT: &str = "archive_count";
const PATH_COUNT: &str = "path_count";

/// The queue pages the plugin reads at most (nori's largest `queue` answer).
const QUEUE_PAGE: u32 = 500;

/// What the rows say when an action runs. They are read each time, never cached in the plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Config {
    count: u32,
    max_per_artist: u32,
    archive_count: u32,
    path_count: u32,
}

impl Config {
    #[cfg(test)]
    const fn defaults() -> Config {
        Config {
            count: DEFAULT_COUNT,
            max_per_artist: DEFAULT_MAX_PER_ARTIST,
            archive_count: DEFAULT_ARCHIVE_COUNT,
            path_count: DEFAULT_PATH_COUNT,
        }
    }
}

/// A row's number, inside its bounds; `default` when the row has no number.
fn bounded(value: Option<Value>, min: u32, max: u32, default: u32) -> u32 {
    match value {
        Some(Value::Level(v)) if v.is_finite() => (v.round() as i64).clamp(min as i64, max as i64) as u32,
        _ => default,
    }
}

/// The rows as they are now. `archive_count` cannot be bounded by another row's current value in nori's
/// manifest, so it is bounded to the count here, when the request is made.
fn config() -> Config {
    let count = bounded(rows::get(COUNT), COUNT_MIN, COUNT_MAX, DEFAULT_COUNT);
    Config {
        count,
        max_per_artist: bounded(rows::get(MAX_PER_ARTIST), ARTIST_MIN, ARTIST_MAX, DEFAULT_MAX_PER_ARTIST),
        archive_count: bounded(rows::get(ARCHIVE_COUNT), 0, COUNT_MAX, DEFAULT_ARCHIVE_COUNT).min(count),
        path_count: bounded(rows::get(PATH_COUNT), PATH_MIN, PATH_MAX, DEFAULT_PATH_COUNT),
    }
}

/// What the plugin asks of nori, behind a trait so unit tests answer it.
trait Host {
    fn similar(&self, id: &str, count: u32, max_per_artist: u32, archive_count: u32) -> Result<Vec<u8>, String>;
    fn path(&self, start: &str, end: &str, count: u32, max_per_artist: u32) -> Result<Vec<u8>, String>;
    fn alchemy(&self, seeds: &[String], subtracts: &[String], count: u32, max_per_artist: u32) -> Result<Vec<u8>, String>;
    fn add_next(&self, ids: &[String]) -> Result<(), String>;
    fn now(&self) -> Now;
    fn queue(&self, start: u32, count: u32) -> Vec<Queued>;
    fn queue_length(&self) -> u32;
    fn profile(&self) -> Option<String>;
    fn settings(&self) -> Config;
    fn store_get(&self, key: &str) -> Option<Vec<u8>>;
    fn store_set(&self, key: &str, value: &[u8]) -> Result<(), String>;
    fn store_remove(&self, key: &str);
    fn notice(&self, tone: notices::Tone, words: &str, args: &[String]);
    fn log(&self, line: &str);
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Now {
    song_id: Option<String>,
    index: Option<u32>,
    shuffle: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Queued {
    id: String,
    external: bool,
}

#[derive(Default)]
struct Nori;

impl Host for Nori {
    fn similar(&self, id: &str, count: u32, max_per_artist: u32, archive_count: u32) -> Result<Vec<u8>, String> {
        let params = vec![
            ("id".to_string(), id.to_string()),
            ("count".to_string(), count.to_string()),
            ("maxPerArtist".to_string(), max_per_artist.to_string()),
            ("archiveCount".to_string(), archive_count.to_string()),
        ];
        subsonic::call("resonanceSimilar", &params).map_err(|e| e.detail)
    }

    fn path(&self, start: &str, end: &str, count: u32, max_per_artist: u32) -> Result<Vec<u8>, String> {
        let params = vec![
            ("startSongId".to_string(), start.to_string()),
            ("endSongId".to_string(), end.to_string()),
            ("count".to_string(), count.to_string()),
            ("maxPerArtist".to_string(), max_per_artist.to_string()),
        ];
        subsonic::call("resonancePath", &params).map_err(|e| e.detail)
    }

    fn alchemy(&self, seeds: &[String], subtracts: &[String], count: u32, max_per_artist: u32) -> Result<Vec<u8>, String> {
        let params = vec![
            ("seedIds".to_string(), seeds.join(",")),
            ("subtractIds".to_string(), subtracts.join(",")),
            ("count".to_string(), count.to_string()),
            ("maxPerArtist".to_string(), max_per_artist.to_string()),
        ];
        subsonic::call("resonanceAlchemy", &params).map_err(|e| e.detail)
    }

    fn add_next(&self, ids: &[String]) -> Result<(), String> {
        session::add(ids, true).map_err(|e| e.detail)
    }

    fn now(&self) -> Now {
        let now = session::now();
        Now { song_id: now.song.map(|s| s.id), index: now.index, shuffle: now.shuffle }
    }

    fn queue(&self, start: u32, count: u32) -> Vec<Queued> {
        session::queue(start, count.min(QUEUE_PAGE)).into_iter().map(|s| Queued { id: s.id, external: s.external }).collect()
    }

    fn queue_length(&self) -> u32 {
        session::queue_length()
    }

    fn profile(&self) -> Option<String> {
        session::current_profile().map(|p| p.id)
    }

    fn settings(&self) -> Config {
        config()
    }

    fn store_get(&self, key: &str) -> Option<Vec<u8>> {
        store::get(key)
    }

    fn store_set(&self, key: &str, value: &[u8]) -> Result<(), String> {
        store::set(key, value).map_err(|e| e.detail)
    }

    fn store_remove(&self, key: &str) {
        store::remove(key);
    }

    fn notice(&self, tone: notices::Tone, words: &str, args: &[String]) {
        notices::show(tone, words, args);
    }

    fn log(&self, line: &str) {
        log::write(log::Level::Warn, line);
    }
}

/// A recommendation answer's `nori` object.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Similar {
    ids: Vec<String>,
    search: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Path {
    ids: Vec<String>,
    connected: bool,
}

/// The `nori` object of an OK Subsonic answer, or None for a refused or unreadable one.
fn nori_object(body: &[u8]) -> Option<serde_json::Value> {
    let root: serde_json::Value = serde_json::from_slice(body).ok()?;
    let response = root.get("subsonic-response")?;
    if response.get("status")?.as_str()? != "ok" {
        return None;
    }
    response.get("nori").cloned()
}

fn strings(value: &serde_json::Value) -> Vec<String> {
    value.as_array().map(|a| a.iter().filter_map(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string).collect()).unwrap_or_default()
}

fn parse_similar(body: &[u8]) -> Option<Similar> {
    let nori = nori_object(body)?;
    let search = nori.get("search").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
    let ids = nori.get("ids").map(strings).unwrap_or_default();
    Some(Similar { ids, search })
}

fn parse_path(body: &[u8]) -> Option<Path> {
    let nori = nori_object(body)?;
    let ids = strings(nori.get("ids")?);
    let connected = nori.get("connected")?.as_bool()?;
    Some(Path { ids, connected })
}

/// Whether an id names a song on the open Subsonic server rather than a provider's external track.
///
/// Nori/Octo-Fiesta marks provider songs as `ext-`, instrumentals as `inst:`, and Resonance read-along
/// instrumentals as `resonance-inst:`. The prefixes are checked without case, so an answer that changes
/// their case still cannot put a provider track in the queue.
fn local_id(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    !id.trim().is_empty() && !lower.starts_with("ext-") && !lower.starts_with("inst:") && !lower.starts_with("resonance-inst:")
}

/// The ids that may go in the queue, in order: local, not already there, not the seed, once each.
fn enqueueable(ids: &[String], skip: &[String], external: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for id in ids {
        if !local_id(id) || skip.iter().any(|s| s == id) || external.iter().any(|s| s == id) || kept.iter().any(|s| s == id) {
            continue;
        }
        kept.push(id.clone());
    }
    kept
}

/// The songs to add after the current one for a path, dropping the start the queue already has.
///
/// A path is used only when it is connected, starts and ends at the two endpoints, fits the call's
/// `count` of links (which counts both endpoints), and holds local ids with no repeats.
fn path_additions(ids: &[String], start: &str, end: &str, connected: bool, count: u32, external: &[String]) -> Option<Vec<String>> {
    if !connected || ids.len() < 2 || ids.len() > count as usize {
        return None;
    }
    if ids.first().map(String::as_str) != Some(start) || ids.last().map(String::as_str) != Some(end) {
        return None;
    }
    let mut seen: Vec<&str> = Vec::new();
    for id in ids {
        if !local_id(id) || external.iter().any(|s| s == id) || seen.contains(&id.as_str()) {
            return None;
        }
        seen.push(id);
    }
    Some(ids[1..].to_vec())
}

/// Whether the queue is still at the same place: profile, current index and song, and not shuffled.
///
/// SDK 1.3.3 has no queue or library revision token. `session::now` and `session::queue` are read
/// before the request and again afterwards, and the read queue's ids/external flags, the profile, the
/// current index, the song and the shuffle flag must all match. A queue edit that leaves every id in
/// the same order and leaves the current index and song unchanged is below this boundary and cannot be
/// noticed through the SDK.
fn same_place(before: &Now, after: &Now, profile_before: &Option<String>, profile_after: &Option<String>, queue_before: &[Queued], queue_after: &[Queued]) -> bool {
    before.song_id == after.song_id
        && before.index == after.index
        && before.shuffle == after.shuffle
        && !after.shuffle
        && profile_before == profile_after
        && queue_before == queue_after
}

fn now_at(queue: &[Queued], now: &Now) -> bool {
    match (now.index, now.song_id.as_deref()) {
        (Some(i), Some(id)) => queue.get(i as usize).is_some_and(|q| q.id == id && !q.external),
        _ => false,
    }
}

fn queued(queue: &[Queued], id: &str) -> bool {
    queue.iter().any(|q| q.id == id)
}

fn external_ids(queue: &[Queued]) -> Vec<String> {
    queue.iter().filter(|q| q.external).map(|q| q.id.clone()).collect()
}

fn playable(song: &Song) -> bool {
    !song.external && local_id(&song.id)
}

fn song_of(item: &Item) -> Option<&Song> {
    match item {
        Item::Song(song) => Some(song),
        _ => None,
    }
}

/// The alchemy seed lists as they are stored for one profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Alchemy {
    seeds: Vec<String>,
    subtracts: Vec<String>,
}

/// Ids from the store, dropping anything that is not a local Subsonic song id.
fn read_ids(host: &dyn Host, key: &str) -> Vec<String> {
    let Some(bytes) = host.store_get(key) else { return Vec::new() };
    let Ok(ids) = serde_json::from_slice::<Vec<String>>(&bytes) else { return Vec::new() };
    let mut kept: Vec<String> = Vec::new();
    for id in ids {
        if !local_id(&id) || kept.iter().any(|s| s == &id) || kept.len() == MAX_SEEDS {
            continue;
        }
        kept.push(id);
    }
    kept
}

fn write_ids(host: &dyn Host, key: &str, ids: &[String]) -> Result<(), String> {
    let bytes = serde_json::to_vec(ids).map_err(|e| e.to_string())?;
    host.store_set(key, &bytes)
}

fn profile_of(host: &dyn Host) -> Option<String> {
    host.profile().filter(|profile| !profile.trim().is_empty())
}

/// The seeds for `profile`. A different profile clears the previous profile's lists, so a seed from
/// one server or account can never be used on another.
fn load_alchemy(host: &dyn Host, profile: &str) -> Alchemy {
    let stored = host.store_get(ALCHEMY_PROFILE).and_then(|bytes| String::from_utf8(bytes).ok());
    if stored.as_deref() != Some(profile) {
        host.store_remove(ALCHEMY_SEEDS);
        host.store_remove(ALCHEMY_SUBTRACTS);
        let _ = host.store_set(ALCHEMY_PROFILE, profile.as_bytes());
        return Alchemy::default();
    }
    Alchemy { seeds: read_ids(host, ALCHEMY_SEEDS), subtracts: read_ids(host, ALCHEMY_SUBTRACTS) }
}

fn save_alchemy(host: &dyn Host, profile: &str, state: &Alchemy) {
    let _ = host.store_set(ALCHEMY_PROFILE, profile.as_bytes());
    if let Err(e) = write_ids(host, ALCHEMY_SEEDS, &state.seeds) {
        host.log(&format!("saving alchemy seeds failed: {e}"));
    }
    if let Err(e) = write_ids(host, ALCHEMY_SUBTRACTS, &state.subtracts) {
        host.log(&format!("saving alchemy subtracts failed: {e}"));
    }
}

/// A song that may seed an alchemy mix: on the open Subsonic server, not a provider track.
fn seed_song(host: &dyn Host, song: &Song) -> Option<(String, Alchemy)> {
    if !playable(song) {
        host.notice(notices::Tone::Problem, "only_local", &[]);
        return None;
    }
    let Some(profile) = profile_of(host) else {
        host.notice(notices::Tone::Problem, "no_profile", &[]);
        return None;
    };
    Some((profile.clone(), load_alchemy(host, &profile)))
}

fn add_seed(host: &dyn Host, song: &Song) {
    let Some((profile, mut state)) = seed_song(host, song) else { return };
    if state.subtracts.iter().any(|id| id == &song.id) {
        host.notice(notices::Tone::Problem, "seed_intersects", &[]);
        return;
    }
    if state.seeds.iter().any(|id| id == &song.id) {
        host.notice(notices::Tone::Problem, "seed_duplicate", &[]);
        return;
    }
    if state.seeds.len() >= MAX_SEEDS {
        host.notice(notices::Tone::Problem, "seeds_full", &[MAX_SEEDS.to_string()]);
        return;
    }
    state.seeds.push(song.id.clone());
    save_alchemy(host, &profile, &state);
    host.notice(notices::Tone::Info, "seed_added", &[state.seeds.len().to_string()]);
}

fn subtract_seed(host: &dyn Host, song: &Song) {
    let Some((profile, mut state)) = seed_song(host, song) else { return };
    if state.seeds.iter().any(|id| id == &song.id) {
        host.notice(notices::Tone::Problem, "seed_intersects", &[]);
        return;
    }
    if state.subtracts.iter().any(|id| id == &song.id) {
        host.notice(notices::Tone::Problem, "subtract_duplicate", &[]);
        return;
    }
    if state.subtracts.len() >= MAX_SEEDS {
        host.notice(notices::Tone::Problem, "subtracts_full", &[MAX_SEEDS.to_string()]);
        return;
    }
    state.subtracts.push(song.id.clone());
    save_alchemy(host, &profile, &state);
    host.notice(notices::Tone::Info, "subtract_added", &[state.subtracts.len().to_string()]);
}

fn clear_seeds(host: &dyn Host) {
    let Some(profile) = profile_of(host) else {
        host.notice(notices::Tone::Problem, "no_profile", &[]);
        return;
    };
    let _ = host.store_set(ALCHEMY_PROFILE, profile.as_bytes());
    host.store_remove(ALCHEMY_SEEDS);
    host.store_remove(ALCHEMY_SUBTRACTS);
    host.notice(notices::Tone::Info, "seeds_cleared", &[]);
}

/// Finds a mix from the stored seeds and shows its search handle. It never queues anything.
fn find_alchemy(host: &dyn Host) {
    let Some(profile) = profile_of(host) else {
        host.notice(notices::Tone::Problem, "no_profile", &[]);
        return;
    };
    let state = load_alchemy(host, &profile);
    if state.seeds.len() < MIN_SEEDS {
        host.notice(notices::Tone::Problem, "need_seeds", &[MIN_SEEDS.to_string()]);
        return;
    }
    if state.seeds.len() > MAX_SEEDS {
        host.notice(notices::Tone::Problem, "too_many_seeds", &[MAX_SEEDS.to_string()]);
        return;
    }
    let config = host.settings();
    let body = match host.alchemy(&state.seeds, &state.subtracts, config.count, config.max_per_artist) {
        Ok(body) => body,
        Err(e) => {
            host.log(&format!("resonanceAlchemy failed: {e}"));
            host.notice(notices::Tone::Problem, "failed", &[]);
            return;
        }
    };
    let Some(similar) = parse_similar(&body) else {
        host.log("resonanceAlchemy was refused or unreadable");
        host.notice(notices::Tone::Problem, "failed", &[]);
        return;
    };
    match similar.search {
        Some(handle) => host.notice(notices::Tone::Info, "find_handle", &[handle]),
        None => host.notice(notices::Tone::Problem, "no_handle", &[]),
    }
}

fn load_similar(host: &dyn Host, id: &str, config: Config, archive_count: u32) -> Option<Similar> {
    match host.similar(id, config.count, config.max_per_artist, archive_count) {
        Ok(body) => match parse_similar(&body) {
            Some(similar) => Some(similar),
            None => {
                host.log(&format!("resonanceSimilar for {id} was refused or unreadable"));
                None
            }
        },
        Err(e) => {
            host.log(&format!("resonanceSimilar for {id} failed: {e}"));
            None
        }
    }
}

fn find_similar(host: &dyn Host, song: &Song) {
    if !playable(song) {
        host.notice(notices::Tone::Problem, "only_local", &[]);
        return;
    }
    let config = host.settings();
    let Some(similar) = load_similar(host, &song.id, config, config.archive_count) else {
        host.notice(notices::Tone::Problem, "failed", &[]);
        return;
    };
    match similar.search {
        Some(handle) => host.notice(notices::Tone::Info, "find_handle", &[handle]),
        None => host.notice(notices::Tone::Problem, "no_handle", &[]),
    }
}

fn queue_similar(host: &dyn Host, song: &Song) {
    if !playable(song) {
        host.notice(notices::Tone::Problem, "only_local", &[]);
        return;
    }
    let config = host.settings();
    // Queuing never uses archive tracks, whatever the find-similar row says.
    let Some(similar) = load_similar(host, &song.id, config, 0) else {
        host.notice(notices::Tone::Problem, "failed", &[]);
        return;
    };
    let queue = host.queue(0, host.queue_length().min(QUEUE_PAGE));
    let ids = enqueueable(&similar.ids, std::slice::from_ref(&song.id), &external_ids(&queue));
    if ids.is_empty() {
        host.notice(notices::Tone::Info, "nothing_to_queue", &[]);
        return;
    }
    match host.add_next(&ids) {
        Ok(()) => host.notice(notices::Tone::Info, "queued", &[ids.len().to_string()]),
        Err(e) => {
            host.log(&format!("adding similar songs failed: {e}"));
            host.notice(notices::Tone::Problem, "failed", &[]);
        }
    }
}

fn path_from_now(host: &dyn Host, end: &Song) {
    if !playable(end) {
        host.notice(notices::Tone::Problem, "only_local", &[]);
        return;
    }
    let config = host.settings();
    let before = host.now();
    let Some(start) = before.song_id.clone().filter(|id| local_id(id)) else {
        host.notice(notices::Tone::Problem, "nothing_playing", &[]);
        return;
    };
    if start == end.id {
        host.notice(notices::Tone::Info, "same_song", &[]);
        return;
    }
    if before.shuffle {
        host.notice(notices::Tone::Problem, "shuffled", &[]);
        return;
    }
    let profile_before = host.profile();
    let queue_before = host.queue(0, host.queue_length().min(QUEUE_PAGE));
    if !now_at(&queue_before, &before) {
        host.notice(notices::Tone::Problem, "moved", &[]);
        return;
    }
    if !queued(&queue_before, &end.id) {
        host.notice(notices::Tone::Problem, "not_queued", &[]);
        return;
    }
    let external = external_ids(&queue_before);
    let body = match host.path(&start, &end.id, config.path_count, config.max_per_artist) {
        Ok(body) => body,
        Err(e) => {
            host.log(&format!("resonancePath {start} to {} failed: {e}", end.id));
            host.notice(notices::Tone::Problem, "path_failed", &[]);
            return;
        }
    };
    let Some(path) = parse_path(&body) else {
        host.log(&format!("resonancePath {start} to {} was refused or unreadable", end.id));
        host.notice(notices::Tone::Problem, "path_failed", &[]);
        return;
    };
    let Some(additions) = path_additions(&path.ids, &start, &end.id, path.connected, config.path_count, &external) else {
        host.log(&format!("resonancePath {start} to {} did not make a usable path", end.id));
        host.notice(notices::Tone::Problem, "path_failed", &[]);
        return;
    };
    let after = host.now();
    let profile_after = host.profile();
    let queue_after = host.queue(0, host.queue_length().min(QUEUE_PAGE));
    if !same_place(&before, &after, &profile_before, &profile_after, &queue_before, &queue_after)
        || !now_at(&queue_after, &after)
        || !queued(&queue_after, &end.id)
    {
        host.notice(notices::Tone::Problem, "moved", &[]);
        return;
    }
    match host.add_next(&additions) {
        Ok(()) => host.notice(notices::Tone::Info, "path_added", &[additions.len().to_string()]),
        Err(e) => {
            host.log(&format!("adding a path failed: {e}"));
            host.notice(notices::Tone::Problem, "path_failed", &[]);
        }
    }
}

fn handle_action(host: &dyn Host, action: &str, items: &[Item]) {
    match action {
        "clear_seeds" => return clear_seeds(host),
        "find_alchemy" => return find_alchemy(host),
        _ => {}
    }
    let Some(song) = items.iter().find_map(song_of) else { return };
    match action {
        "find_similar" => find_similar(host, song),
        "queue_similar" => queue_similar(host, song),
        "path_from_now" => path_from_now(host, song),
        "add_seed" => add_seed(host, song),
        "subtract_seed" => subtract_seed(host, song),
        _ => {}
    }
}

#[derive(Default)]
struct ResonanceCompanion;

impl Slots for ResonanceCompanion {
    fn menu(&mut self, action: String, items: Vec<Item>) {
        handle_action(&Nori, &action, &items);
    }
}

/// The advanced rows, on their own page: counts asked of the server, shared by the similar-songs,
/// path and alchemy actions.
const ROWS: &[Row] = &[
    Row::new("note", RowKind::Note),
    Row::page(SETTINGS).hint("settings_hint").glyph(Glyph::Tune),
    Row::level(COUNT, COUNT_MIN as f64, COUNT_MAX as f64, 1.0, DEFAULT_COUNT as f64).hint("count_hint").on(SETTINGS),
    Row::level(MAX_PER_ARTIST, ARTIST_MIN as f64, ARTIST_MAX as f64, 1.0, DEFAULT_MAX_PER_ARTIST as f64).hint("artist_hint").on(SETTINGS),
    Row::level(ARCHIVE_COUNT, 0.0, COUNT_MAX as f64, 1.0, DEFAULT_ARCHIVE_COUNT as f64).hint("archive_hint").on(SETTINGS),
    Row::level(PATH_COUNT, PATH_MIN as f64, PATH_MAX as f64, 1.0, DEFAULT_PATH_COUNT as f64).hint("path_hint").on(SETTINGS),
];

const MANIFEST: Manifest = Manifest {
    permissions: &[Permission::Subsonic, Permission::PlaybackRead, Permission::PlaybackControl],
    rows: ROWS,
    menu: &[
        MenuAction::new("find_similar", Glyph::Search, &[ItemKind::Song]),
        MenuAction::new("queue_similar", Glyph::Add, &[ItemKind::Song]),
        MenuAction::new("path_from_now", Glyph::Play, &[ItemKind::Song]),
        MenuAction::new("add_seed", Glyph::Add, &[ItemKind::Song]),
        MenuAction::new("subtract_seed", Glyph::Tune, &[ItemKind::Song]),
        MenuAction::new("clear_seeds", Glyph::Info, &[ItemKind::Song]),
        MenuAction::new("find_alchemy", Glyph::Sparkle, &[ItemKind::Song]),
    ],
    category: Category::Playback,
    ..Manifest::new("fm.nori.personal.resonance-companion")
};

nori_plugin_sdk::plugin!(ResonanceCompanion, MANIFEST, slots);

#[cfg(test)]
mod tests {
    use super::*;
    use nori_plugin_sdk::types::Explicit;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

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

    fn ok_nori(nori: &str) -> Vec<u8> {
        format!(r#"{{"subsonic-response":{{"status":"ok","nori":{nori}}}}}"#).into_bytes()
    }

    type AlchemyCall = (Vec<String>, Vec<String>, u32, u32);

    struct FakeHost {
        config: Cell<Config>,
        similar_body: Result<Vec<u8>, String>,
        path_body: Result<Vec<u8>, String>,
        alchemy_body: Result<Vec<u8>, String>,
        nows: RefCell<VecDeque<Now>>,
        queues: RefCell<VecDeque<Vec<Queued>>>,
        profiles: RefCell<VecDeque<Option<String>>>,
        similar_calls: RefCell<Vec<(String, u32, u32, u32)>>,
        path_calls: RefCell<Vec<(String, String, u32, u32)>>,
        alchemy_calls: RefCell<Vec<AlchemyCall>>,
        store: RefCell<std::collections::HashMap<String, Vec<u8>>>,
        added: RefCell<Vec<Vec<String>>>,
        notices: RefCell<Vec<(notices::Tone, String, Vec<String>)>>,
    }

    impl FakeHost {
        fn new() -> FakeHost {
            FakeHost {
                config: Cell::new(Config::defaults()),
                similar_body: Ok(ok_nori(r#"{"ids":[],"search":"mix42"}"#)),
                path_body: Ok(ok_nori(r#"{"ids":[],"connected":true}"#)),
                alchemy_body: Ok(ok_nori(r#"{"ids":[],"search":"mix42"}"#)),
                nows: RefCell::new(VecDeque::new()),
                queues: RefCell::new(VecDeque::new()),
                profiles: RefCell::new(VecDeque::new()),
                similar_calls: Default::default(),
                path_calls: Default::default(),
                alchemy_calls: Default::default(),
                store: Default::default(),
                added: Default::default(),
                notices: Default::default(),
            }
        }

        fn settings(self, config: Config) -> FakeHost {
            self.config.set(config);
            self
        }

        fn now(self, now: Now) -> FakeHost {
            self.nows.borrow_mut().push_back(now);
            self
        }

        fn queues(self, queues: Vec<Vec<Queued>>) -> FakeHost {
            self.queues.borrow_mut().extend(queues);
            self
        }

        fn queue(self, queue: Vec<Queued>) -> FakeHost {
            self.queues(vec![queue])
        }

        fn profiles(self, profiles: Vec<Option<String>>) -> FakeHost {
            self.profiles.borrow_mut().extend(profiles);
            self
        }

        fn profile(self, profile: &str) -> FakeHost {
            *self.profiles.borrow_mut() = VecDeque::from([Some(profile.to_string())]);
            self
        }

        fn kinds(&self) -> Vec<(notices::Tone, String)> {
            self.notices.borrow().iter().map(|(t, w, _)| (*t, w.clone())).collect()
        }
    }

    impl Host for FakeHost {
        fn similar(&self, id: &str, count: u32, max_per_artist: u32, archive_count: u32) -> Result<Vec<u8>, String> {
            self.similar_calls.borrow_mut().push((id.into(), count, max_per_artist, archive_count));
            self.similar_body.clone()
        }

        fn path(&self, start: &str, end: &str, count: u32, max_per_artist: u32) -> Result<Vec<u8>, String> {
            self.path_calls.borrow_mut().push((start.into(), end.into(), count, max_per_artist));
            self.path_body.clone()
        }

        fn alchemy(&self, seeds: &[String], subtracts: &[String], count: u32, max_per_artist: u32) -> Result<Vec<u8>, String> {
            self.alchemy_calls.borrow_mut().push((seeds.to_vec(), subtracts.to_vec(), count, max_per_artist));
            self.alchemy_body.clone()
        }

        fn add_next(&self, ids: &[String]) -> Result<(), String> {
            self.added.borrow_mut().push(ids.to_vec());
            Ok(())
        }

        fn now(&self) -> Now {
            let mut nows = self.nows.borrow_mut();
            if nows.len() > 1 {
                nows.pop_front().unwrap()
            } else {
                nows.front().cloned().unwrap()
            }
        }

        fn queue(&self, _start: u32, _count: u32) -> Vec<Queued> {
            let mut queues = self.queues.borrow_mut();
            if queues.len() > 1 {
                queues.pop_front().unwrap()
            } else {
                queues.front().cloned().unwrap_or_default()
            }
        }

        fn queue_length(&self) -> u32 {
            self.queues.borrow().front().map(|q| q.len() as u32).unwrap_or(0)
        }

        fn profile(&self) -> Option<String> {
            let mut profiles = self.profiles.borrow_mut();
            if profiles.len() > 1 {
                profiles.pop_front().unwrap()
            } else {
                profiles.front().cloned().unwrap_or_else(|| Some("p1".into()))
            }
        }

        fn settings(&self) -> Config {
            self.config.get()
        }

        fn store_get(&self, key: &str) -> Option<Vec<u8>> {
            self.store.borrow().get(key).cloned()
        }

        fn store_set(&self, key: &str, value: &[u8]) -> Result<(), String> {
            self.store.borrow_mut().insert(key.into(), value.to_vec());
            Ok(())
        }

        fn store_remove(&self, key: &str) {
            self.store.borrow_mut().remove(key);
        }

        fn notice(&self, tone: notices::Tone, words: &str, args: &[String]) {
            self.notices.borrow_mut().push((tone, words.into(), args.to_vec()));
        }

        fn log(&self, _line: &str) {}
    }

    fn playing(id: &str, index: u32) -> Now {
        Now { song_id: Some(id.into()), index: Some(index), shuffle: false }
    }

    fn queued(id: &str, external: bool) -> Queued {
        Queued { id: id.into(), external }
    }

    fn settings(count: u32, max_per_artist: u32, archive_count: u32, path_count: u32) -> Config {
        Config { count, max_per_artist, archive_count, path_count }
    }

    #[test]
    fn similar_answers_are_read_from_the_nori_object() {
        let similar = parse_similar(&ok_nori(r#"{"ids":["s2","s3"],"search":"mix7a"}"#)).unwrap();
        assert_eq!(similar.ids, vec!["s2", "s3"]);
        assert_eq!(similar.search.as_deref(), Some("mix7a"));

        assert!(parse_similar(br#"{"subsonic-response":{"status":"failed"}}"#).is_none());
        assert!(parse_similar(b"not json").is_none());
    }

    #[test]
    fn row_numbers_are_inside_their_bounds() {
        assert_eq!(bounded(Some(Value::Level(0.0)), COUNT_MIN, COUNT_MAX, DEFAULT_COUNT), COUNT_MIN);
        assert_eq!(bounded(Some(Value::Level(999.0)), COUNT_MIN, COUNT_MAX, DEFAULT_COUNT), COUNT_MAX);
        assert_eq!(bounded(Some(Value::Level(19.6)), COUNT_MIN, COUNT_MAX, DEFAULT_COUNT), 20);
        assert_eq!(bounded(Some(Value::Level(f64::NAN)), COUNT_MIN, COUNT_MAX, DEFAULT_COUNT), DEFAULT_COUNT);
        assert_eq!(bounded(None, COUNT_MIN, COUNT_MAX, DEFAULT_COUNT), DEFAULT_COUNT);
        assert_eq!(bounded(Some(Value::Level(0.0)), 0, COUNT_MAX, DEFAULT_ARCHIVE_COUNT), 0);
    }

    #[test]
    fn recommendations_drop_external_ids_duplicates_and_the_seed() {
        let ids = vec!["s2".into(), "ext-a".into(), "s1".into(), "s2".into(), "s3".into(), String::new()];
        assert_eq!(enqueueable(&ids, &["s1".into()], &["ext-known".into()]), vec!["s2", "s3"]);
        assert_eq!(enqueueable(&["ext-known".into()], &[], &["ext-known".into()]), Vec::<String>::new());
    }

    #[test]
    fn provider_id_prefixes_are_filtered_without_case() {
        assert!(!local_id("ext-1"));
        assert!(!local_id("EXT-1"));
        assert!(!local_id("Ext-1"));
        assert!(!local_id("inst:1"));
        assert!(!local_id("INST:1"));
        assert!(!local_id("Inst:1"));
        assert!(!local_id("resonance-inst:1"));
        assert!(!local_id("RESONANCE-INST:1"));
        assert!(!local_id("Resonance-Inst:1"));
        assert!(local_id("s1"));
        assert!(!local_id(""));
        assert!(!local_id("  "));

        let ids = vec!["EXT-a".into(), "INST:b".into(), "Resonance-Inst:c".into(), "s2".into()];
        assert_eq!(enqueueable(&ids, &[], &[]), vec!["s2"]);
    }

    #[test]
    fn path_answers_are_read_with_their_connected_flag() {
        let path = parse_path(&ok_nori(r#"{"ids":["s1","s2","s9"],"connected":true}"#)).unwrap();
        assert_eq!(path.ids, vec!["s1", "s2", "s9"]);
        assert!(path.connected);

        assert!(parse_path(&ok_nori(r#"{"ids":["s1","s9"]}"#)).is_none());
        assert!(parse_path(br#"{"subsonic-response":{"status":"failed"}}"#).is_none());
    }

    #[test]
    fn a_path_counts_both_endpoints_and_drops_the_start() {
        let ids = vec!["s1".into(), "s2".into(), "s9".into()];
        assert_eq!(path_additions(&ids, "s1", "s9", true, 3, &[]), Some(vec!["s2".into(), "s9".into()]));
        assert_eq!(path_additions(&ids, "s1", "s9", true, 2, &[]), None);
        assert_eq!(path_additions(&ids, "s1", "s9", false, 3, &[]), None);
        assert_eq!(path_additions(&ids, "s0", "s9", true, 3, &[]), None);
        assert_eq!(path_additions(&ids, "s1", "s8", true, 3, &[]), None);
        assert_eq!(path_additions(&["s1".into(), "s1".into(), "s9".into()], "s1", "s9", true, 3, &[]), None);
        assert_eq!(path_additions(&["s1".into(), "EXT-a".into(), "s9".into()], "s1", "s9", true, 3, &[]), None);
        assert_eq!(path_additions(&["s1".into(), "s2".into(), "s9".into()], "s1", "s9", true, 1, &[]), None);
    }

    #[test]
    fn the_same_place_needs_the_profile_index_song_queue_and_no_shuffle() {
        let before = playing("s1", 2);
        let queue = vec![queued("s1", false), queued("s2", false), queued("s9", false)];
        assert!(same_place(&before, &before.clone(), &Some("p1".into()), &Some("p1".into()), &queue, &queue));
        assert!(!same_place(&before, &playing("s2", 2), &Some("p1".into()), &Some("p1".into()), &queue, &queue));
        assert!(!same_place(&before, &playing("s1", 3), &Some("p1".into()), &Some("p1".into()), &queue, &queue));
        assert!(!same_place(&before, &before.clone(), &Some("p1".into()), &Some("p2".into()), &queue, &queue));
        assert!(!same_place(&before, &Now { shuffle: true, ..before.clone() }, &Some("p1".into()), &Some("p1".into()), &queue, &queue));
        assert!(!same_place(&before, &before.clone(), &Some("p1".into()), &Some("p1".into()), &queue, &[queued("s2", false)]));
    }

    #[test]
    fn find_similar_uses_the_archive_row_and_the_other_rows() {
        let host = FakeHost::new()
            .settings(settings(7, 3, 5, 9))
            .with_similar(r#"{"ids":[],"search":"mixabc"}"#);
        handle_action(&host, "find_similar", &[Item::Song(song("s1", false))]);
        assert_eq!(*host.similar_calls.borrow(), vec![("s1".to_string(), 7, 3, 5)]);
        let notices = host.notices.borrow();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, notices::Tone::Info);
        assert_eq!(notices[0].1, "find_handle");
        assert_eq!(notices[0].2, vec!["mixabc".to_string()]);
    }

    #[test]
    fn queue_similar_always_asks_without_archive_tracks() {
        let host = FakeHost::new()
            .settings(settings(7, 3, 5, 9))
            .now(playing("s1", 0))
            .queue(vec![queued("s1", false), queued("ext-a", true)])
            .with_similar(r#"{"ids":["s2","ext-a","s1","s2","s3"],"search":"mix"}"#);
        handle_action(&host, "queue_similar", &[Item::Song(song("s1", false))]);
        assert_eq!(*host.similar_calls.borrow(), vec![("s1".to_string(), 7, 3, 0)]);
        assert_eq!(*host.added.borrow(), vec![vec!["s2".to_string(), "s3".to_string()]]);
        assert_eq!(host.kinds(), vec![(notices::Tone::Info, "queued".into())]);
    }

    #[test]
    fn path_from_now_uses_the_path_rows_and_adds_after_current() {
        let host = FakeHost::new()
            .settings(settings(20, 4, 5, 3))
            .now(playing("s1", 0))
            .now(playing("s1", 0))
            .queue(vec![queued("s1", false), queued("s2", false), queued("s9", false)])
            .with_path(r#"{"ids":["s1","s2","s9"],"connected":true}"#);
        handle_action(&host, "path_from_now", &[Item::Song(song("s9", false))]);
        assert_eq!(*host.path_calls.borrow(), vec![("s1".to_string(), "s9".to_string(), 3, 4)]);
        assert_eq!(*host.added.borrow(), vec![vec!["s2".to_string(), "s9".to_string()]]);
        assert_eq!(host.kinds(), vec![(notices::Tone::Info, "path_added".into())]);
    }

    #[test]
    fn path_from_now_refuses_a_path_longer_than_the_row() {
        let host = FakeHost::new()
            .settings(settings(20, 2, 0, 2))
            .now(playing("s1", 0))
            .queue(vec![queued("s1", false), queued("s9", false)])
            .with_path(r#"{"ids":["s1","s2","s9"],"connected":true}"#);
        handle_action(&host, "path_from_now", &[Item::Song(song("s9", false))]);
        assert!(host.added.borrow().is_empty());
        assert_eq!(host.kinds(), vec![(notices::Tone::Problem, "path_failed".into())]);
    }

    #[test]
    fn path_from_now_refuses_shuffled_or_changed_queues() {
        let shuffled = FakeHost::new()
            .now(Now { shuffle: true, ..playing("s1", 0) })
            .queue(vec![queued("s1", false), queued("s9", false)]);
        handle_action(&shuffled, "path_from_now", &[Item::Song(song("s9", false))]);
        assert!(shuffled.added.borrow().is_empty());
        assert_eq!(shuffled.kinds(), vec![(notices::Tone::Problem, "shuffled".into())]);

        let moved = FakeHost::new()
            .now(playing("s1", 0))
            .now(playing("s2", 1))
            .queue(vec![queued("s1", false), queued("s2", false), queued("s9", false)])
            .with_path(r#"{"ids":["s1","s2","s9"],"connected":true}"#);
        handle_action(&moved, "path_from_now", &[Item::Song(song("s9", false))]);
        assert!(moved.added.borrow().is_empty());
        assert_eq!(moved.kinds(), vec![(notices::Tone::Problem, "moved".into())]);
    }

    #[test]
    fn path_from_now_refuses_a_changed_profile_or_queue_after_the_answer() {
        let profile = FakeHost::new()
            .now(playing("s1", 0))
            .now(playing("s1", 0))
            .profiles(vec![Some("p1".into()), Some("p2".into())])
            .queue(vec![queued("s1", false), queued("s9", false)])
            .with_path(r#"{"ids":["s1","s2","s9"],"connected":true}"#);
        handle_action(&profile, "path_from_now", &[Item::Song(song("s9", false))]);
        assert!(profile.added.borrow().is_empty());
        assert_eq!(profile.kinds(), vec![(notices::Tone::Problem, "moved".into())]);

        let queue = FakeHost::new()
            .now(playing("s1", 0))
            .now(playing("s1", 0))
            .queues(vec![
                vec![queued("s1", false), queued("s2", false), queued("s9", false)],
                vec![queued("s1", false), queued("s9", false)],
            ])
            .with_path(r#"{"ids":["s1","s2","s9"],"connected":true}"#);
        handle_action(&queue, "path_from_now", &[Item::Song(song("s9", false))]);
        assert!(queue.added.borrow().is_empty());
        assert_eq!(queue.kinds(), vec![(notices::Tone::Problem, "moved".into())]);
    }

    #[test]
    fn path_from_now_needs_the_endpoint_in_the_queue() {
        let host = FakeHost::new()
            .now(playing("s1", 0))
            .queue(vec![queued("s1", false)])
            .with_path(r#"{"ids":["s1","s9"],"connected":true}"#);
        handle_action(&host, "path_from_now", &[Item::Song(song("s9", false))]);
        assert!(host.added.borrow().is_empty());
        assert_eq!(host.kinds(), vec![(notices::Tone::Problem, "not_queued".into())]);
    }

    #[test]
    fn external_songs_are_not_used_as_seeds() {
        let host = FakeHost::new().queue(vec![queued("ext-a", true)]).with_similar(r#"{"ids":["s2"],"search":"mix"}"#);
        handle_action(&host, "queue_similar", &[Item::Song(song("ext-a", true))]);
        assert!(host.added.borrow().is_empty());
        assert_eq!(host.kinds(), vec![(notices::Tone::Problem, "only_local".into())]);

        let prefixed = FakeHost::new().with_similar(r#"{"ids":["s2"],"search":"mix"}"#);
        handle_action(&prefixed, "queue_similar", &[Item::Song(song("RESONANCE-INST:a", false))]);
        assert!(prefixed.added.borrow().is_empty());
        assert!(prefixed.similar_calls.borrow().is_empty());
        assert_eq!(prefixed.kinds(), vec![(notices::Tone::Problem, "only_local".into())]);
    }

    fn remember(host: &FakeHost, profile: &str, seeds: &[&str], subtracts: &[&str]) {
        let state = Alchemy {
            seeds: seeds.iter().map(|id| id.to_string()).collect(),
            subtracts: subtracts.iter().map(|id| id.to_string()).collect(),
        };
        save_alchemy(host, profile, &state);
    }

    #[test]
    fn alchemy_seed_lists_are_per_profile_and_cleared_when_it_changes() {
        let host = FakeHost::new();
        remember(&host, "p1", &["s1"], &["s9"]);
        assert_eq!(load_alchemy(&host, "p1").seeds, vec!["s1"]);
        assert_eq!(load_alchemy(&host, "p1").subtracts, vec!["s9"]);

        assert_eq!(load_alchemy(&host, "p2"), Alchemy::default());
        assert_eq!(load_alchemy(&host, "p1"), Alchemy::default());
    }

    #[test]
    fn stored_alchemy_ids_are_local_and_capped() {
        let host = FakeHost::new();
        host.store_set(ALCHEMY_SEEDS, br#"["s1","EXT-a","INST:b","Resonance-Inst:c","s1","s2","s3","s4","s5","s6"]"#).unwrap();
        assert_eq!(read_ids(&host, ALCHEMY_SEEDS), vec!["s1", "s2", "s3", "s4", "s5"]);
    }

    #[test]
    fn adding_alchemy_seeds_rejects_duplicates_intersections_and_a_full_list() {
        let host = FakeHost::new().profile("p1");
        add_seed(&host, &song("s1", false));
        add_seed(&host, &song("s2", false));
        assert_eq!(host.kinds().last(), Some(&(notices::Tone::Info, "seed_added".into())));

        add_seed(&host, &song("s1", false));
        assert_eq!(host.kinds().last(), Some(&(notices::Tone::Problem, "seed_duplicate".into())));

        subtract_seed(&host, &song("s2", false));
        assert_eq!(host.kinds().last(), Some(&(notices::Tone::Problem, "seed_intersects".into())));

        subtract_seed(&host, &song("s9", false));
        add_seed(&host, &song("s9", false));
        assert_eq!(host.kinds().last(), Some(&(notices::Tone::Problem, "seed_intersects".into())));

        subtract_seed(&host, &song("s9", false));
        assert_eq!(host.kinds().last(), Some(&(notices::Tone::Problem, "subtract_duplicate".into())));

        add_seed(&host, &song("s3", false));
        add_seed(&host, &song("s4", false));
        add_seed(&host, &song("s5", false));
        assert_eq!(load_alchemy(&host, "p1").seeds, vec!["s1", "s2", "s3", "s4", "s5"]);
        add_seed(&host, &song("s6", false));
        assert_eq!(host.kinds().last(), Some(&(notices::Tone::Problem, "seeds_full".into())));
        assert_eq!(load_alchemy(&host, "p1").seeds.len(), MAX_SEEDS);

        subtract_seed(&host, &song("t1", false));
        assert_eq!(host.kinds().last(), Some(&(notices::Tone::Info, "subtract_added".into())));
    }

    #[test]
    fn find_alchemy_sends_the_joined_lists_and_opens_the_search_handle() {
        let host = FakeHost::new().profile("p1").settings(settings(7, 3, 5, 9)).with_alchemy(r#"{"ids":["s3","s4"],"search":"mixabc"}"#);
        remember(&host, "p1", &["s1", "s2"], &["s9"]);
        handle_action(&host, "find_alchemy", &[]);
        assert_eq!(*host.alchemy_calls.borrow(), vec![(vec!["s1".to_string(), "s2".to_string()], vec!["s9".to_string()], 7, 3)]);
        assert!(host.added.borrow().is_empty());
        let notices = host.notices.borrow();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, notices::Tone::Info);
        assert_eq!(notices[0].1, "find_handle");
        assert_eq!(notices[0].2, vec!["mixabc".to_string()]);
    }

    #[test]
    fn find_alchemy_needs_two_seeds() {
        let host = FakeHost::new().profile("p1").with_alchemy(r#"{"ids":["s3"],"search":"mix"}"#);
        remember(&host, "p1", &["s1"], &[]);
        handle_action(&host, "find_alchemy", &[]);
        assert!(host.alchemy_calls.borrow().is_empty());
        assert_eq!(host.kinds(), vec![(notices::Tone::Problem, "need_seeds".into())]);
    }

    #[test]
    fn external_and_placeholder_songs_are_never_alchemy_seeds() {
        let host = FakeHost::new().profile("p1");
        for bad in [song("ext-a", true), song("INST:b", false), song("Resonance-Inst:c", false)] {
            handle_action(&host, "add_seed", &[Item::Song(bad)]);
            assert_eq!(host.kinds().last(), Some(&(notices::Tone::Problem, "only_local".into())));
        }
        assert_eq!(load_alchemy(&host, "p1"), Alchemy::default());
    }

    #[test]
    fn clear_seeds_empties_both_lists() {
        let host = FakeHost::new().profile("p1");
        remember(&host, "p1", &["s1", "s2"], &["s9"]);
        handle_action(&host, "clear_seeds", &[]);
        assert_eq!(host.kinds(), vec![(notices::Tone::Info, "seeds_cleared".into())]);
        assert_eq!(load_alchemy(&host, "p1"), Alchemy::default());
    }

    #[test]
    fn alchemy_actions_need_an_open_profile() {
        let host = FakeHost::new().profiles(vec![None]);
        handle_action(&host, "add_seed", &[Item::Song(song("s1", false))]);
        handle_action(&host, "clear_seeds", &[]);
        handle_action(&host, "find_alchemy", &[]);
        assert!(host.alchemy_calls.borrow().is_empty());
        assert_eq!(host.kinds(), vec![(notices::Tone::Problem, "no_profile".into()); 3]);
    }

    impl FakeHost {
        fn with_similar(mut self, nori: &str) -> FakeHost {
            self.similar_body = Ok(ok_nori(nori));
            self
        }

        fn with_path(mut self, nori: &str) -> FakeHost {
            self.path_body = Ok(ok_nori(nori));
            self
        }

        fn with_alchemy(mut self, nori: &str) -> FakeHost {
            self.alchemy_body = Ok(ok_nori(nori));
            self
        }
    }
}
