//! Presence relay: sends what nori plays to a manually configured Octo-Fiesta server, so another
//! listener or a display can follow along. It is off until the user turns it on and enters the server's
//! address, a scoped token and a device name of their own. Only that address is called, with the token
//! as a bearer credential. The token lives in a Secret row and is never logged; response bodies are not
//! logged at all. Playing snapshots may add a bounded cover identifier, never a URL, path or image.

use nori_plugin_sdk::hooks::Event;
use nori_plugin_sdk::http::{self, Method, Request as HttpRequest};
use nori_plugin_sdk::types::{Header, Song, Value};
use nori_plugin_sdk::{log, notices, rows, session, settings, store, Category, Glyph, Hook, Hooks, Lifecycle, Manifest, Permission, Row, RowKind};

/// Where the token and the counters live in the plugin's store.
const SEQUENCE_KEY: &str = "sequence";
const SESSION_KEY: &str = "session";
const TIMEOUT_MS: u32 = 4_000;

const ENABLED: &str = "enabled";
const URL: &str = "url";
const SECRET: &str = "secret";
const DEVICE_ID: &str = "device_id";
const STATUS: &str = "status";

/// The server's limits, so a valid local state is never rejected as malformed.
const MAX_ID: usize = 128;
const MAX_TEXT: usize = 300;
const MAX_MS: u64 = 86_400_000;
const SPEED_MIN: f64 = 0.25;
const SPEED_MAX: f64 = 4.0;
const MAX_COVER_ID: usize = 200;

/// The profile-less prefix of a session id.
const LOCAL_SESSION: &str = "local";

/// A YouTube Music song id is `yt-` followed by an eleven-character video id.
const YOUTUBE_PREFIX: &str = "yt-";
const YOUTUBE_VIDEO_ID_LEN: usize = 11;

/// What the request carries, in the order the Octo-Fiesta endpoint expects.
#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    device_id: String,
    session_id: String,
    sequence: u64,
    playing: bool,
    title: String,
    artist: String,
    album: String,
    duration_ms: u64,
    position_ms: u64,
    speed: f64,
    cover_id: Option<String>,
}

/// The configured rows, read only when a request is made.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Config {
    enabled: bool,
    url: String,
    secret: String,
    device_id: String,
}

/// What nori reports at the moment of a request.
#[derive(Clone, Debug)]
struct Now {
    playing: bool,
    song: Option<Song>,
    position_ms: u64,
    speed: f64,
}

/// A validated destination and credential. The secret stays here and is never logged.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    url: String,
    secret: String,
    device_id: String,
}

/// A failure the plugin can tell the user about, without the secret or the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failed {
    Off,
    NotConfigured,
    Http(Option<u16>),
}

/// A transport failure, with no response body or credential in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendFailure {
    Timeout,
    Network,
    Other,
}

/// What the plugin asks of nori, behind a trait so unit tests answer it.
trait Host {
    fn config(&self) -> Config;
    fn now(&self) -> Now;
    fn profile(&self) -> Option<String>;
    fn next_sequence(&self) -> u64;
    fn next_session(&self) -> u64;
    fn send(&self, url: &str, secret: &str, body: &str) -> Result<u16, SendFailure>;
    fn status(&self, words: &str, args: &[String]);
    fn notice(&self, tone: notices::Tone, words: &str, args: &[String]);
    fn log(&self, line: &str);
}

fn text_of(value: Option<Value>) -> String {
    match value {
        Some(Value::Text(s)) => s.trim().to_string(),
        _ => String::new(),
    }
}

fn config() -> Config {
    Config {
        enabled: matches!(rows::get(ENABLED), Some(Value::Switch(true))),
        url: text_of(rows::get(URL)),
        secret: text_of(rows::get(SECRET)),
        device_id: text_of(rows::get(DEVICE_ID)),
    }
}

fn speed_of(value: Option<Value>) -> f64 {
    match value {
        Some(Value::Level(v)) if v.is_finite() => v,
        _ => 1.0,
    }
}

#[derive(Default)]
struct Nori;

impl Host for Nori {
    fn config(&self) -> Config {
        config()
    }

    fn now(&self) -> Now {
        let now = session::now();
        Now {
            playing: now.playing,
            song: now.song,
            position_ms: now.position_ms,
            speed: speed_of(settings::effective("playback.speed")),
        }
    }

    fn profile(&self) -> Option<String> {
        session::current_profile().map(|p| p.id)
    }

    fn next_sequence(&self) -> u64 {
        let next = sequence_next(counter(SEQUENCE_KEY));
        write_counter(SEQUENCE_KEY, next);
        next
    }

    fn next_session(&self) -> u64 {
        let current = counter(SESSION_KEY);
        let next = current.saturating_add(1);
        write_counter(SESSION_KEY, next);
        next
    }

    fn send(&self, url: &str, secret: &str, body: &str) -> Result<u16, SendFailure> {
        let request = HttpRequest {
            method: Method::Post,
            url: url.to_string(),
            headers: headers(secret),
            body: Some(body.as_bytes().to_vec()),
            timeout_ms: Some(TIMEOUT_MS),
        };
        match http::fetch(&request) {
            Ok(answer) => Ok(answer.status),
            Err(e) => Err(match e.kind {
                nori_plugin_sdk::types::ErrorKind::Timeout => SendFailure::Timeout,
                nori_plugin_sdk::types::ErrorKind::Network => SendFailure::Network,
                _ => SendFailure::Other,
            }),
        }
    }

    fn status(&self, words: &str, args: &[String]) {
        rows::set_status(STATUS, words, args);
    }

    fn notice(&self, tone: notices::Tone, words: &str, args: &[String]) {
        notices::show(tone, words, args);
    }

    fn log(&self, line: &str) {
        log::write(log::Level::Warn, line);
    }
}

fn counter(key: &str) -> u64 {
    store::get(key).and_then(|bytes| bytes.get(..8).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes)).unwrap_or(0)
}

fn write_counter(key: &str, value: u64) {
    let _ = store::set(key, &value.to_le_bytes());
}

/// The endpoint for a configured base address or full endpoint, with `/api/nori/presence` once.
fn endpoint(base: &str) -> Option<String> {
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() || base.chars().any(char::is_whitespace) || !(base.starts_with("http://") || base.starts_with("https://")) {
        return None;
    }
    if base.to_ascii_lowercase().ends_with("/api/nori/presence") {
        Some(base.to_string())
    } else {
        Some(format!("{base}/api/nori/presence"))
    }
}

/// The first `max` characters of `text`, after trimming its ends.
fn bounded_text(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

fn bounded_ms(ms: u64) -> u64 {
    ms.min(MAX_MS)
}

/// A playback speed as presence reports it: finite, inside the server's range, three decimals.
fn reported_speed(speed: f64) -> f64 {
    let speed = if speed.is_finite() { speed } else { 1.0 };
    ((speed.clamp(SPEED_MIN, SPEED_MAX) * 1000.0).round()) / 1000.0
}

fn sequence_next(current: u64) -> u64 {
    current.saturating_add(1)
}

fn session_id(profile: Option<&str>, counter: u64) -> String {
    let prefix = profile.map(str::trim).filter(|p| !p.is_empty()).unwrap_or(LOCAL_SESSION);
    // Keep the counter's whole suffix so a long profile id cannot make two sessions look the same.
    let suffix = format!("-{counter}");
    let keep = MAX_ID.saturating_sub(suffix.chars().count());
    format!("{}{suffix}", bounded_text(prefix, keep))
}

fn youtube_song_id(id: &str) -> bool {
    let Some(raw) = id.strip_prefix(YOUTUBE_PREFIX) else { return false };
    raw.len() == YOUTUBE_VIDEO_ID_LEN && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_cover_id(id: &str) -> bool {
    id.len() <= MAX_COVER_ID
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// YouTube supplies a public video ID. Subsonic accepts a bare cover ID or the song ID.
fn song_cover_id(song: &Song) -> Option<String> {
    if youtube_song_id(&song.id) {
        return Some(song.id.clone());
    }
    let candidate = song.cover.as_deref().unwrap_or(&song.id);
    valid_cover_id(candidate).then(|| candidate.to_string())
}

fn target(config: &Config, require_enabled: bool) -> Result<Target, Failed> {
    if require_enabled && !config.enabled {
        return Err(Failed::Off);
    }
    let Some(url) = endpoint(&config.url) else { return Err(Failed::NotConfigured) };
    if config.secret.is_empty() {
        return Err(Failed::NotConfigured);
    }
    let device_id = bounded_text(&config.device_id, MAX_ID);
    if device_id.is_empty() {
        return Err(Failed::NotConfigured);
    }
    Ok(Target { url, secret: config.secret.clone(), device_id })
}

fn snapshot(target: &Target, now: &Now, session_id: String, sequence: u64) -> Snapshot {
    let (title, artist, album, duration_ms) = match &now.song {
        Some(song) => (
            bounded_text(&song.title, MAX_TEXT),
            bounded_text(&song.artist, MAX_TEXT),
            bounded_text(&song.album, MAX_TEXT),
            bounded_ms(song.duration as u64 * 1000),
        ),
        None => (String::new(), String::new(), String::new(), 0),
    };
    Snapshot {
        device_id: target.device_id.clone(),
        session_id,
        sequence,
        playing: now.playing,
        title,
        artist,
        album,
        duration_ms,
        position_ms: bounded_ms(now.position_ms),
        speed: reported_speed(now.speed),
        cover_id: if now.playing { now.song.as_ref().and_then(song_cover_id) } else { None },
    }
}

/// The clear sent when the opt-in row is turned off: no song, no position, not playing.
fn clear_snapshot(target: &Target, now: &Now, session_id: String, sequence: u64) -> Snapshot {
    Snapshot {
        device_id: target.device_id.clone(),
        session_id,
        sequence,
        playing: false,
        title: String::new(),
        artist: String::new(),
        album: String::new(),
        duration_ms: 0,
        position_ms: 0,
        speed: reported_speed(now.speed),
        cover_id: None,
    }
}

fn body(snapshot: &Snapshot) -> String {
    let mut value = serde_json::json!({
        "deviceId": &snapshot.device_id,
        "sessionId": &snapshot.session_id,
        "sequence": snapshot.sequence,
        "playing": snapshot.playing,
        "title": &snapshot.title,
        "artist": &snapshot.artist,
        "album": &snapshot.album,
        "durationMs": snapshot.duration_ms,
        "positionMs": snapshot.position_ms,
        "speed": snapshot.speed,
    });
    if let Some(cover_id) = &snapshot.cover_id {
        value["coverId"] = serde_json::Value::String(cover_id.clone());
    }
    value.to_string()
}

fn headers(secret: &str) -> Vec<Header> {
    vec![Header { name: "Content-Type".into(), value: "application/json".into() }, Header { name: "Authorization".into(), value: format!("Bearer {secret}") }]
}

/// The plugin's in-memory playback lifecycle: a fresh session after a play starts, kept through songs
/// and the pause message, then left behind for the next play.
#[derive(Default)]
struct State {
    session: Option<String>,
    active: bool,
}

impl State {
    fn begin(&mut self, host: &dyn Host, profile: Option<&str>) {
        self.session = Some(session_id(profile, host.next_session()));
        self.active = true;
    }

    fn current(&mut self, host: &dyn Host, profile: Option<&str>) -> String {
        self.session.clone().unwrap_or_else(|| {
            let id = session_id(profile, host.next_session());
            self.session = Some(id.clone());
            id
        })
    }
}

fn log_failure(host: &dyn Host, failure: SendFailure) {
    host.log(match failure {
        SendFailure::Timeout => "presence relay: request timed out",
        SendFailure::Network => "presence relay: network error",
        SendFailure::Other => "presence relay: request failed",
    });
}

/// Sends the current state, or the clear when `clear` is true. A clear is allowed while the opt-in row
/// is already off, so turning it off can tell the server to stop showing this device.
fn send(host: &dyn Host, state: &mut State, clear: bool, require_enabled: bool) -> Result<(), Failed> {
    let config = host.config();
    let target = match target(&config, require_enabled) {
        Ok(target) => target,
        Err(failed) => {
            if matches!(failed, Failed::NotConfigured) {
                host.status("not_configured", &[]);
            }
            return Err(failed);
        }
    };
    let now = host.now();
    let profile = host.profile();
    if !clear && now.playing && !state.active {
        state.begin(host, profile.as_deref());
    }
    let session = state.current(host, profile.as_deref());
    let sequence = host.next_sequence();
    let snapshot = if clear { clear_snapshot(&target, &now, session, sequence) } else { snapshot(&target, &now, session, sequence) };
    let body = body(&snapshot);
    match host.send(&target.url, &target.secret, &body) {
        Ok(status) if (200..300).contains(&status) => {
            if clear {
                host.status("off", &[]);
            } else {
                host.status("sent", &[status.to_string()]);
            }
            Ok(())
        }
        Ok(status) => {
            host.log(&format!("presence relay: HTTP {status}"));
            host.status("send_failed_status", &[status.to_string()]);
            Err(Failed::Http(Some(status)))
        }
        Err(failure) => {
            log_failure(host, failure);
            host.status("send_failed", &[]);
            Err(Failed::Http(None))
        }
    }
}

struct PresenceRelay<H = Nori> {
    state: State,
    host: H,
}

impl Default for PresenceRelay<Nori> {
    fn default() -> PresenceRelay<Nori> {
        PresenceRelay { state: State::default(), host: Nori }
    }
}

impl<H: Host> PresenceRelay<H> {
    #[cfg(test)]
    fn with_host(host: H) -> PresenceRelay<H> {
        PresenceRelay { state: State::default(), host }
    }
}

impl<H: Host> Hooks for PresenceRelay<H> {
    fn on(&mut self, event: Event) {
        if !matches!(event, Event::PlaybackStarted | Event::PlaybackPaused | Event::SongChanged(_)) {
            return;
        }
        if !self.host.config().enabled {
            return;
        }
        let now = self.host.now();
        let profile = self.host.profile();
        match &event {
            Event::PlaybackStarted => {
                if !self.state.active || self.state.session.is_none() {
                    self.state.begin(&self.host, profile.as_deref());
                }
            }
            Event::SongChanged(_) => {
                if now.playing && !self.state.active {
                    self.state.begin(&self.host, profile.as_deref());
                }
            }
            Event::PlaybackPaused => {}
            _ => {}
        }
        let _ = send(&self.host, &mut self.state, false, true);
        if matches!(event, Event::PlaybackPaused) {
            self.state.active = false;
        }
    }
}

impl<H: Host> Lifecycle for PresenceRelay<H> {
    fn start(&mut self) {
        let config = self.host.config();
        if !config.enabled {
            self.host.status("off", &[]);
            return;
        }
        let now = self.host.now();
        let profile = self.host.profile();
        self.state.begin(&self.host, profile.as_deref());
        self.state.active = now.playing;
        match send(&self.host, &mut self.state, false, true) {
            Ok(()) => {}
            Err(Failed::NotConfigured) => self.host.status("not_configured", &[]),
            Err(_) => {}
        }
    }

    fn changed(&mut self, row: String, value: Value) {
        if row != ENABLED {
            let config = self.host.config();
            let status = if !config.enabled {
                "off"
            } else if target(&config, false).is_err() {
                "not_configured"
            } else {
                "ready"
            };
            self.host.status(status, &[]);
            return;
        }
        match value {
            Value::Switch(false) => {
                let _ = send(&self.host, &mut self.state, true, false);
                self.state.active = false;
                self.state.session = None;
            }
            Value::Switch(true) => {
                let now = self.host.now();
                let profile = self.host.profile();
                self.state.begin(&self.host, profile.as_deref());
                self.state.active = now.playing;
                match send(&self.host, &mut self.state, false, false) {
                    Ok(()) => {}
                    Err(Failed::NotConfigured) => self.host.status("not_configured", &[]),
                    Err(_) => {}
                }
            }
            _ => {}
        }
    }

    fn action(&mut self, id: String) {
        if id != "test" {
            return;
        }
        match send(&self.host, &mut self.state, false, true) {
            Ok(()) => self.host.notice(notices::Tone::Info, "test_sent", &[]),
            Err(Failed::Off) => self.host.notice(notices::Tone::Problem, "turn_on_first", &[]),
            Err(Failed::NotConfigured) => self.host.notice(notices::Tone::Problem, "not_configured", &[]),
            Err(Failed::Http(status)) => {
                let words = if let Some(status) = status { format!("The server answered HTTP {status}") } else { "Could not reach the server".to_string() };
                self.host.notice(notices::Tone::Problem, "test_failed", &[words]);
            }
        }
    }
}

const ROWS: &[Row] = &[
    Row::new("note", RowKind::Note),
    Row::switch(ENABLED, false).hint("enabled_hint"),
    Row::new("server", RowKind::Section),
    Row::new(URL, RowKind::Text).hint("url_hint").glyph(Glyph::Globe),
    Row::new(SECRET, RowKind::Secret).hint("secret_hint").glyph(Glyph::Key),
    Row::new(DEVICE_ID, RowKind::Text).hint("device_hint").glyph(Glyph::Speaker),
    Row::new("test", RowKind::Action).glyph(Glyph::Play),
    Row::new(STATUS, RowKind::Status).glyph(Glyph::Info),
];

const MANIFEST: Manifest = Manifest {
    net: &["*", "lan"],
    rows: ROWS,
    permissions: &[Permission::PlaybackRead],
    hooks: &[Hook::PlaybackStarted, Hook::PlaybackPaused, Hook::SongChanged],
    category: Category::Other,
    ..Manifest::new("fm.nori.personal.presence-relay")
};

nori_plugin_sdk::plugin!(PresenceRelay, MANIFEST, lifecycle, hooks);

#[cfg(test)]
mod tests {
    use super::*;
    use nori_plugin_sdk::types::Explicit;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    fn song() -> Song {
        Song {
            id: "s1".into(),
            title: "One".into(),
            artist: "Ada".into(),
            artist_id: None,
            artists: Vec::new(),
            album: "First".into(),
            album_id: None,
            cover: None,
            duration: 185,
            track: 1,
            disc: 1,
            year: 2024,
            genre: None,
            starred: false,
            external: false,
            explicit: Explicit::Unknown,
            replay_gain: None,
            bpm: 0,
            rating: 0,
        }
    }

    fn song_with(id: &str, cover: Option<&str>) -> Song {
        Song { id: id.into(), cover: cover.map(str::to_string), ..song() }
    }

    fn playing(song: Song) -> Now {
        Now { playing: true, song: Some(song), position_ms: 12_345, speed: 1.25 }
    }

    fn config(enabled: bool) -> Config {
        Config { enabled, url: "https://fiesta.example".into(), secret: "scoped-token".into(), device_id: "desk".into() }
    }

    fn now(playing: bool) -> Now {
        Now { playing, song: Some(song()), position_ms: 12_345, speed: 1.25 }
    }

    #[derive(Default)]
    struct Sent {
        url: String,
        secret: String,
        body: String,
    }

    struct FakeHost {
        config: RefCell<Config>,
        nows: RefCell<VecDeque<Now>>,
        profile: Option<String>,
        sequences: Cell<u64>,
        sessions: Cell<u64>,
        sent: RefCell<Vec<Sent>>,
        answers: RefCell<VecDeque<Result<u16, SendFailure>>>,
        statuses: RefCell<Vec<(String, Vec<String>)>>,
        notices: RefCell<Vec<(notices::Tone, String)>>,
        logs: RefCell<Vec<String>>,
    }

    impl Default for FakeHost {
        fn default() -> FakeHost {
            FakeHost {
                config: RefCell::new(config(true)),
                nows: RefCell::new(VecDeque::new()),
                profile: Some("profile-1".into()),
                sequences: Cell::new(41),
                sessions: Cell::new(0),
                sent: Default::default(),
                answers: Default::default(),
                statuses: Default::default(),
                notices: Default::default(),
                logs: Default::default(),
            }
        }
    }

    impl FakeHost {
        fn with_config(self, config: Config) -> FakeHost {
            *self.config.borrow_mut() = config;
            self
        }

        fn with_now(self, now: Now) -> FakeHost {
            self.nows.borrow_mut().push_back(now);
            self
        }

        fn answers(self, answers: Vec<Result<u16, SendFailure>>) -> FakeHost {
            self.answers.borrow_mut().extend(answers);
            self
        }

        fn body(&self, at: usize) -> serde_json::Value {
            serde_json::from_str(&self.sent.borrow()[at].body).unwrap()
        }
    }

    impl Host for FakeHost {
        fn config(&self) -> Config {
            self.config.borrow().clone()
        }

        fn now(&self) -> Now {
            let mut nows = self.nows.borrow_mut();
            if nows.len() > 1 {
                nows.pop_front().unwrap()
            } else {
                nows.front().cloned().unwrap_or_else(|| now(true))
            }
        }

        fn profile(&self) -> Option<String> {
            self.profile.clone()
        }

        fn next_sequence(&self) -> u64 {
            let next = sequence_next(self.sequences.get());
            self.sequences.set(next);
            next
        }

        fn next_session(&self) -> u64 {
            let next = self.sessions.get() + 1;
            self.sessions.set(next);
            next
        }

        fn send(&self, url: &str, secret: &str, body: &str) -> Result<u16, SendFailure> {
            self.sent.borrow_mut().push(Sent { url: url.into(), secret: secret.into(), body: body.into() });
            self.answers.borrow_mut().pop_front().unwrap_or(Ok(204))
        }

        fn status(&self, words: &str, args: &[String]) {
            self.statuses.borrow_mut().push((words.into(), args.to_vec()));
        }

        fn notice(&self, tone: notices::Tone, words: &str, _args: &[String]) {
            self.notices.borrow_mut().push((tone, words.into()));
        }

        fn log(&self, line: &str) {
            self.logs.borrow_mut().push(line.into());
        }
    }

    #[test]
    fn endpoints_are_joined_once() {
        assert_eq!(endpoint("https://fiesta.example").as_deref(), Some("https://fiesta.example/api/nori/presence"));
        assert_eq!(endpoint("https://fiesta.example/").as_deref(), Some("https://fiesta.example/api/nori/presence"));
        assert_eq!(endpoint("https://fiesta.example/api/nori/presence").as_deref(), Some("https://fiesta.example/api/nori/presence"));
        assert_eq!(endpoint("https://fiesta.example/api/nori/presence/").as_deref(), Some("https://fiesta.example/api/nori/presence"));
        assert_eq!(endpoint("http://10.0.0.2:4533").as_deref(), Some("http://10.0.0.2:4533/api/nori/presence"));
        assert_eq!(endpoint(""), None);
        assert_eq!(endpoint("fiesta.example"), None);
        assert_eq!(endpoint("https://fiesta example"), None);
    }

    #[test]
    fn the_body_has_the_presence_fields_and_never_the_secret() {
        let target = target(&config(true), true).unwrap();
        let presence = snapshot(&target, &now(true), "profile-1-1".into(), 7);
        let value: serde_json::Value = serde_json::from_str(&body(&presence)).unwrap();
        assert_eq!(value["deviceId"], "desk");
        assert_eq!(value["sessionId"], "profile-1-1");
        assert_eq!(value["sequence"], 7);
        assert_eq!(value["playing"], true);
        assert_eq!(value["title"], "One");
        assert_eq!(value["artist"], "Ada");
        assert_eq!(value["album"], "First");
        assert_eq!(value["durationMs"], 185_000);
        assert_eq!(value["positionMs"], 12_345);
        assert_eq!(value["speed"], 1.25);
        assert!(value.get("secret").is_none());
        assert!(!body(&presence).contains("token"));
    }

    #[test]
    fn playing_snapshots_send_safe_cover_ids() {
        let target = target(&config(true), true).unwrap();

        let navidrome = snapshot(&target, &playing(song_with("song-1", Some("al-123"))), "s".into(), 1);
        assert_eq!(navidrome.cover_id.as_deref(), Some("al-123"));
        let value: serde_json::Value = serde_json::from_str(&body(&navidrome)).unwrap();
        assert_eq!(value["coverId"], "al-123");

        let dotted = snapshot(&target, &playing(song_with("song-1", Some("cover.v1-2_3"))), "s".into(), 1);
        assert_eq!(dotted.cover_id.as_deref(), Some("cover.v1-2_3"));

        let longest = "a".repeat(MAX_COVER_ID);
        let longest_song = song_with("song-1", Some(&longest));
        let bounded = snapshot(&target, &playing(longest_song), "s".into(), 1);
        assert_eq!(bounded.cover_id.as_deref(), Some(longest.as_str()));

        let youtube = snapshot(&target, &playing(song_with("yt-dQw4w9WgXcQ", Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"))), "s".into(), 1);
        assert_eq!(youtube.cover_id.as_deref(), Some("yt-dQw4w9WgXcQ"));
        let value: serde_json::Value = serde_json::from_str(&body(&youtube)).unwrap();
        assert_eq!(value["coverId"], "yt-dQw4w9WgXcQ");

        let youtube_without_cover = snapshot(&target, &playing(song_with("yt-MPREb_x1234", None)), "s".into(), 1);
        assert_eq!(youtube_without_cover.cover_id.as_deref(), Some("yt-MPREb_x1234"));
    }

    #[test]
    fn unsafe_cover_values_are_never_sent() {
        let target = target(&config(true), true).unwrap();
        let too_long = "a".repeat(MAX_COVER_ID + 1);
        let covers = [
            "https://music.example/rest/getCoverArt?id=al-1&size=320&token=secret",
            "http://10.0.0.2:4533/rest/getCoverArt?id=al-1",
            "/var/music/cover.jpg",
            "C:\\music\\cover.jpg",
            "al-1?size=320&token=secret",
            "al-1#fragment",
            "al 1",
            "al/1",
            "al%201",
            "álbum",
            "_al",
            "-al",
            ".al",
            "",
            "al:1",
            "al\n1",
            too_long.as_str(),
        ];
        for cover in covers {
            let presence = snapshot(&target, &playing(song_with("song-1", Some(cover))), "s".into(), 1);
            assert_eq!(presence.cover_id, None, "cover {cover:?} was accepted");
            let raw = body(&presence);
            let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
            assert!(value.get("coverId").is_none(), "cover {cover:?} was sent");
            assert!(!raw.contains("secret"), "secret leaked from {cover:?}");
        }
    }

    #[test]
    fn only_a_missing_cover_falls_back_to_the_song_id() {
        assert_eq!(song_cover_id(&song_with("song_123", None)).as_deref(), Some("song_123"));
        assert_eq!(song_cover_id(&song_with("song_123", Some("al-9"))).as_deref(), Some("al-9"));
        assert_eq!(song_cover_id(&song_with("song_123", Some("https://music.example/cover.jpg"))), None);
        assert_eq!(song_cover_id(&song_with("local:/music/file.flac", None)), None);
        assert_eq!(song_cover_id(&song_with("_song", None)), None);
        assert_eq!(song_cover_id(&song_with(&"s".repeat(MAX_COVER_ID + 1), None)), None);
    }

    #[test]
    fn youtube_ids_must_be_exactly_yt_and_eleven_video_characters() {
        let cover = Some("https://i.ytimg.com/vi/x/hqdefault.jpg");
        for id in ["yt-dQw4w9WgXc", "yt-dQw4w9WgXcQQ", "yt-dQw4w9WgXc!", "yt-", "ytdQw4w9WgXcQ", "YT-dQw4w9WgXcQ"] {
            assert_eq!(song_cover_id(&song_with(id, cover)), None, "{id}");
        }
        assert_eq!(song_cover_id(&song_with("yt-dQw4w9WgXcQ", cover)).as_deref(), Some("yt-dQw4w9WgXcQ"));
        assert_eq!(song_cover_id(&song_with("yt-MPREb_x1234", cover)).as_deref(), Some("yt-MPREb_x1234"));
    }

    #[test]
    fn pauses_and_clears_omit_the_cover_id() {
        let target = target(&config(true), true).unwrap();
        let with_cover = song_with("s1", Some("al-1"));
        let paused_now = Now { playing: false, song: Some(with_cover.clone()), position_ms: 12_345, speed: 1.25 };
        let paused: serde_json::Value = serde_json::from_str(&body(&snapshot(&target, &paused_now, "s".into(), 1))).unwrap();
        assert_eq!(paused["playing"], false);
        assert_eq!(paused["positionMs"], 12_345);
        assert_eq!(paused["speed"], 1.25);
        assert!(paused.get("coverId").is_none());

        let cleared: serde_json::Value = serde_json::from_str(&body(&clear_snapshot(&target, &now(false), "s".into(), 1))).unwrap();
        assert!(cleared.get("coverId").is_none());

        let mut plugin = PresenceRelay::with_host(
            FakeHost::default().with_now(playing(with_cover.clone())).with_now(playing(with_cover)).with_now(paused_now.clone()).with_now(paused_now).with_now(now(true)),
        );
        plugin.on(Event::PlaybackStarted);
        assert_eq!(plugin.host.body(0)["coverId"], "al-1");
        plugin.on(Event::PlaybackPaused);
        assert_eq!(plugin.host.body(1)["playing"], false);
        assert!(plugin.host.body(1).get("coverId").is_none());
        *plugin.host.config.borrow_mut() = config(false);
        plugin.changed(ENABLED.into(), Value::Switch(false));
        assert_eq!(plugin.host.body(2)["playing"], false);
        assert!(plugin.host.body(2).get("coverId").is_none());
    }

    #[test]
    fn values_are_bounded_to_what_the_server_accepts() {
        let mut long = config(true);
        long.device_id = "d".repeat(200);
        let target = target(&long, true).unwrap();
        assert_eq!(target.device_id.chars().count(), MAX_ID);

        let mut long_song = song();
        long_song.title = "t".repeat(400);
        long_song.artist = "a".repeat(400);
        long_song.album = "b".repeat(400);
        long_song.duration = 100_000_000;
        let long_now = Now { playing: true, song: Some(long_song), position_ms: 100_000_000, speed: 9.0 };
        let presence = snapshot(&target, &long_now, "s".into(), 1);
        assert_eq!(presence.title.chars().count(), MAX_TEXT);
        assert_eq!(presence.artist.chars().count(), MAX_TEXT);
        assert_eq!(presence.album.chars().count(), MAX_TEXT);
        assert_eq!(presence.duration_ms, MAX_MS);
        assert_eq!(presence.position_ms, MAX_MS);
        assert_eq!(presence.speed, SPEED_MAX);

        assert_eq!(reported_speed(0.1), SPEED_MIN);
        assert_eq!(reported_speed(f64::NAN), 1.0);
        assert_eq!(reported_speed(f64::INFINITY), 1.0);
    }

    #[test]
    fn a_missing_device_id_is_not_configured_instead_of_a_shared_default() {
        let mut unset = config(true);
        unset.device_id.clear();
        assert_eq!(target(&unset, true), Err(Failed::NotConfigured));
        let mut plugin = PresenceRelay::with_host(FakeHost::default().with_config(unset));
        plugin.on(Event::PlaybackStarted);
        assert!(plugin.host.sent.borrow().is_empty());
        assert_eq!(plugin.host.statuses.borrow().last().map(|s| s.0.as_str()), Some("not_configured"));
    }

    #[test]
    fn sequences_never_go_back_and_sessions_change_with_each_play() {
        let mut plugin = PresenceRelay::with_host(FakeHost::default().with_now(now(true)).with_now(now(true)).with_now(now(true)).with_now(now(true)).with_now(now(false)).with_now(now(false)).with_now(now(true)).with_now(now(true)));
        plugin.on(Event::PlaybackStarted);
        plugin.on(Event::SongChanged(Some(song())));
        plugin.on(Event::PlaybackPaused);
        assert_eq!(plugin.host.sent.borrow().len(), 3);
        let first = plugin.host.body(0);
        let second = plugin.host.body(1);
        let paused = plugin.host.body(2);
        assert_eq!(first["sequence"], 42);
        assert_eq!(second["sequence"], 43);
        assert_eq!(paused["sequence"], 44);
        assert_eq!(first["sessionId"], second["sessionId"]);
        assert_eq!(first["sessionId"], paused["sessionId"]);
        assert_eq!(paused["playing"], false);

        plugin.on(Event::PlaybackStarted);
        let resumed = plugin.host.body(3);
        assert_ne!(resumed["sessionId"], first["sessionId"]);
        assert_eq!(resumed["playing"], true);
    }

    #[test]
    fn turning_the_row_off_sends_a_clear_with_the_configured_credentials() {
        let mut plugin = PresenceRelay::with_host(FakeHost::default().with_now(now(true)));
        plugin.on(Event::PlaybackStarted);
        *plugin.host.config.borrow_mut() = config(false);
        plugin.changed(ENABLED.into(), Value::Switch(false));

        assert_eq!(plugin.host.sent.borrow().len(), 2);
        let sent = &plugin.host.sent.borrow()[1];
        assert_eq!(sent.url, "https://fiesta.example/api/nori/presence");
        assert_eq!(sent.secret, "scoped-token");
        let clear = plugin.host.body(1);
        assert_eq!(clear["playing"], false);
        assert_eq!(clear["title"], "");
        assert_eq!(clear["artist"], "");
        assert_eq!(clear["album"], "");
        assert_eq!(clear["durationMs"], 0);
        assert_eq!(clear["positionMs"], 0);
        assert_eq!(plugin.host.statuses.borrow().last().map(|s| s.0.as_str()), Some("off"));
    }

    #[test]
    fn turning_the_row_on_publishes_the_current_state() {
        let mut plugin = PresenceRelay::with_host(FakeHost::default().with_now(now(true)));
        *plugin.host.config.borrow_mut() = config(false);
        plugin.on(Event::PlaybackStarted);
        assert!(plugin.host.sent.borrow().is_empty());

        *plugin.host.config.borrow_mut() = config(true);
        plugin.changed(ENABLED.into(), Value::Switch(true));
        assert_eq!(plugin.host.sent.borrow().len(), 1);
        assert_eq!(plugin.host.body(0)["playing"], true);
        assert_eq!(plugin.host.body(0)["title"], "One");
    }

    #[test]
    fn starting_and_the_test_action_send_the_current_state() {
        let mut plugin = PresenceRelay::with_host(FakeHost::default().with_now(now(true)));
        plugin.start();
        assert_eq!(plugin.host.sent.borrow().len(), 1);
        assert_eq!(plugin.host.body(0)["playing"], true);

        *plugin.host.answers.borrow_mut() = VecDeque::from([Ok(500)]);
        plugin.action("test".into());
        assert_eq!(plugin.host.notices.borrow().last().map(|n| n.1.as_str()), Some("test_failed"));
    }

    #[test]
    fn statuses_timeouts_and_bodies_never_put_the_token_or_answer_in_the_log() {
        let mut plugin = PresenceRelay::with_host(FakeHost::default().with_now(now(true)).answers(vec![Ok(500), Err(SendFailure::Timeout)]));
        plugin.on(Event::PlaybackStarted);
        plugin.on(Event::PlaybackStarted);
        let statuses: Vec<String> = plugin.host.statuses.borrow().iter().map(|s| s.0.clone()).collect();
        assert!(statuses.contains(&"send_failed_status".into()));
        assert!(statuses.contains(&"send_failed".into()));
        for line in plugin.host.logs.borrow().iter() {
            assert!(!line.contains("scoped-token"));
            assert!(!line.contains("One"));
            assert!(!line.contains("Ada"));
        }
    }

    #[test]
    fn a_short_song_still_makes_a_valid_state() {
        let target = target(&config(true), true).unwrap();
        let presence = clear_snapshot(&target, &now(false), "local-1".into(), 1);
        assert_eq!(presence.title, "");
        assert_eq!(presence.duration_ms, 0);
        let value: serde_json::Value = serde_json::from_str(&body(&presence)).unwrap();
        assert_eq!(value["deviceId"], "desk");
        assert_eq!(value["playing"], false);
    }

    #[test]
    fn the_token_is_a_bearer_credential() {
        let headers = headers("scoped-token");
        assert_eq!(headers[0].name, "Content-Type");
        assert_eq!(headers[1].name, "Authorization");
        assert_eq!(headers[1].value, "Bearer scoped-token");
    }
}
