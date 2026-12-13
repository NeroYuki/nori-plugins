//! Music assistant: asks the listener's own Octo-Fiesta server about a song or a typed question. The
//! server is configured by hand with an origin and a scoped pairing token. Nothing is asked on a track
//! change: only the song menu action, the custom question action and the explicit Details view use it.
//! Answers are cached only for the open profile and the song they are about, and only briefly.

use std::time::{Duration, Instant};

use nori_plugin_sdk::slots::InfoLine;
use nori_plugin_sdk::types::{Item, Song, Value as RowValue};
use nori_plugin_sdk::{http, log, notices, rows, session, Category, Glyph, ItemKind, Lifecycle, Manifest, MenuAction, Permission, Place, Row, RowKind, Slots};
use serde_json::{json, Map, Value as Json};

const ROUTE: &str = "/api/nori/assistant/ask";
const TIMEOUT_MS: u32 = 12_000;

const ORIGIN: &str = "origin";
const TOKEN: &str = "token";
const WEB_SEARCH: &str = "web_search";
const QUESTION: &str = "question";
const STATUS: &str = "status";
const ASK: &str = "ask";

const MAX_QUESTION: usize = 2_000;
const MAX_ANSWER: usize = 8_000;
const MAX_SONG_ID: usize = 512;
const MAX_SONG_TEXT: usize = 300;
const MAX_SOURCES: usize = 8;
const MAX_SOURCE_ID: usize = 200;
const MAX_SOURCE_TITLE: usize = 300;
const MAX_SOURCE_URL: usize = 2_048;
const MAX_REASON: usize = 300;

/// How long an answer stays on a song's Details page.
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// The bounded question the song menu asks, so opening the action never sends a whole track's history.
const PRESET_QUESTION: &str = "What should I know about this song?";

/// The configured rows, read when a request is made.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Config {
    endpoint: Option<String>,
    token: String,
    web_search: bool,
}

fn text_of(value: Option<RowValue>) -> String {
    match value {
        Some(RowValue::Text(s)) => s.trim().to_string(),
        _ => String::new(),
    }
}

fn web_search_of(value: Option<RowValue>) -> bool {
    matches!(value, Some(RowValue::Switch(true)))
}

/// `base`'s origin or path prefix with `route` added once.
fn endpoint(base: &str, route: &str) -> Option<String> {
    let base = base.trim().trim_end_matches('/');
    if base.is_empty() || base.chars().any(char::is_whitespace) || !(base.starts_with("http://") || base.starts_with("https://")) {
        return None;
    }
    if base.to_ascii_lowercase().ends_with(&route.to_ascii_lowercase()) {
        Some(base.to_string())
    } else {
        Some(format!("{base}{route}"))
    }
}

fn config() -> Config {
    Config {
        endpoint: endpoint(&text_of(rows::get(ORIGIN)), ROUTE),
        token: text_of(rows::get(TOKEN)),
        web_search: web_search_of(rows::get(WEB_SEARCH)),
    }
}

/// The first `max` characters of `text`, after trimming its ends.
fn bounded_text(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

fn bounded_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The only part of a song this plugin sends: its id, title, artist and album, each bounded.
fn song_json(song: Option<&Song>) -> Json {
    let mut song_fields = Map::new();
    if let Some(song) = song {
        if !song.id.trim().is_empty() {
            song_fields.insert("id".into(), Json::String(bounded_text(&song.id, MAX_SONG_ID)));
        }
        if !song.title.trim().is_empty() {
            song_fields.insert("title".into(), Json::String(bounded_text(&song.title, MAX_SONG_TEXT)));
        }
        if !song.artist.trim().is_empty() {
            song_fields.insert("artist".into(), Json::String(bounded_text(&song.artist, MAX_SONG_TEXT)));
        }
        if !song.album.trim().is_empty() {
            song_fields.insert("album".into(), Json::String(bounded_text(&song.album, MAX_SONG_TEXT)));
        }
    }
    Json::Object(song_fields)
}

fn ask_body(question: &str, web_search: bool, song: Option<&Song>) -> String {
    json!({
        "question": bounded_text(question, MAX_QUESTION),
        "webSearch": web_search,
        "song": song_json(song),
    })
    .to_string()
}

fn headers(token: &str) -> Vec<nori_plugin_sdk::types::Header> {
    vec![
        nori_plugin_sdk::types::Header { name: "Content-Type".into(), value: "application/json".into() },
        nori_plugin_sdk::types::Header { name: "Authorization".into(), value: format!("Bearer {token}") },
    ]
}

/// A source the server returned, kept only when its address is plainly http(s).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    id: String,
    title: String,
    url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Answer {
    answer: String,
    sources: Vec<Source>,
    partial: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AnswerError {
    /// A 503 with the server's bounded error and reason, for the caller's status line.
    Unavailable { error: String, reason: String },
    Status(u16),
    Invalid,
}

/// Whether `url` is a plain http(s) address a Details link may open. It is deliberately stricter than
/// "starts with http", so a returned `javascript:` or relative address can never become a link.
fn safe_http_url(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() || url.chars().count() > MAX_SOURCE_URL {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"))?;
    let rest = &url[url.len() - rest.len()..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with('@') || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(url.to_string())
}

fn parse_sources(value: Option<&Json>) -> Vec<Source> {
    let mut sources = Vec::new();
    for source in value.and_then(Json::as_array).into_iter().flatten().take(MAX_SOURCES * 2) {
        if sources.len() == MAX_SOURCES {
            break;
        }
        let Some(id) = source.get("id").and_then(Json::as_str) else { continue };
        let Some(title) = source.get("title").and_then(Json::as_str) else { continue };
        let Some(url) = source.get("url").and_then(Json::as_str) else { continue };
        let Some(url) = safe_http_url(url) else { continue };
        sources.push(Source {
            id: bounded_text(id, MAX_SOURCE_ID),
            title: bounded_text(title, MAX_SOURCE_TITLE),
            url,
        });
    }
    sources
}

/// A 200 answer, or a 503 refusal. Other statuses are kept as a status only; the body is never logged.
fn parse_answer(status: u16, body: &[u8]) -> Result<Answer, AnswerError> {
    if status == 200 {
        let Ok(value) = serde_json::from_slice::<Json>(body) else { return Err(AnswerError::Invalid) };
        let Some(answer) = value.get("answer").and_then(Json::as_str) else { return Err(AnswerError::Invalid) };
        Ok(Answer {
            answer: bounded_chars(answer, MAX_ANSWER),
            sources: parse_sources(value.get("sources")),
            partial: value.get("partial").and_then(Json::as_bool).unwrap_or(false),
        })
    } else if status == 503 {
        let value = serde_json::from_slice::<Json>(body).ok();
        let error = value.as_ref().and_then(|v| v.get("error")).and_then(Json::as_str).map(|s| bounded_text(s, MAX_REASON)).unwrap_or_default();
        let reason = value.as_ref().and_then(|v| v.get("reason")).and_then(Json::as_str).map(|s| bounded_text(s, MAX_REASON)).unwrap_or_default();
        Err(AnswerError::Unavailable { error, reason })
    } else {
        Err(AnswerError::Status(status))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HttpAnswer {
    status: u16,
    body: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendFailure {
    Timeout,
    Network,
    Other,
}

/// What the plugin asks of nori, behind a trait so unit tests answer it.
trait Host {
    fn config(&self) -> Config;
    fn profile(&self) -> Option<String>;
    fn now_song(&self) -> Option<Song>;
    fn now(&self) -> Instant;
    fn send(&self, url: &str, token: &str, body: &str) -> Result<HttpAnswer, SendFailure>;
    fn status(&self, words: &str, args: &[String]);
    fn notice(&self, tone: notices::Tone, words: &str, args: &[String]);
    fn log(&self, line: &str);
}

#[derive(Default)]
struct Nori;

impl Host for Nori {
    fn config(&self) -> Config {
        config()
    }

    fn profile(&self) -> Option<String> {
        session::current_profile().map(|p| p.id)
    }

    fn now_song(&self) -> Option<Song> {
        session::now().song
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn send(&self, url: &str, token: &str, body: &str) -> Result<HttpAnswer, SendFailure> {
        let request = http::Request {
            method: http::Method::Post,
            url: url.to_string(),
            headers: headers(token),
            body: Some(body.as_bytes().to_vec()),
            timeout_ms: Some(TIMEOUT_MS),
        };
        http::fetch(&request).map(|answer| HttpAnswer { status: answer.status, body: answer.body }).map_err(|e| match e.kind {
            nori_plugin_sdk::types::ErrorKind::Timeout => SendFailure::Timeout,
            nori_plugin_sdk::types::ErrorKind::Network => SendFailure::Network,
            _ => SendFailure::Other,
        })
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

#[derive(Clone, Debug)]
struct Cached {
    profile: String,
    song_id: String,
    answer: Answer,
    at: Instant,
}

impl Cached {
    fn valid(&self, profile: &str, song_id: &str, now: Instant) -> bool {
        self.profile == profile && self.song_id == song_id && now.saturating_duration_since(self.at) < CACHE_TTL
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Failed {
    NotConfigured,
    EmptyQuestion,
    Stale,
    Unavailable,
    Invalid,
    Send,
    Http(u16),
}

fn log_failure(host: &dyn Host, failure: SendFailure) {
    host.log(match failure {
        SendFailure::Timeout => "music assistant: request timed out",
        SendFailure::Network => "music assistant: network error",
        SendFailure::Other => "music assistant: request failed",
    });
}

/// Asks the server and, when the profile and current song are unchanged, keeps the answer for the
/// profile and song it is about. A response that arrives after either changed is not stored.
fn ask(host: &dyn Host, cache: &mut Option<Cached>, question: &str, song: Option<&Song>) -> Result<(), Failed> {
    let config = host.config();
    let Some(url) = config.endpoint else {
        host.status("not_configured", &[]);
        return Err(Failed::NotConfigured);
    };
    if config.token.is_empty() {
        host.status("not_configured", &[]);
        return Err(Failed::NotConfigured);
    }
    let question = bounded_text(question, MAX_QUESTION);
    if question.is_empty() {
        host.status("enter_question", &[]);
        return Err(Failed::EmptyQuestion);
    }
    let profile_before = host.profile();
    let now_song_before = host.now_song();
    let body = ask_body(&question, config.web_search, song);
    let answer = match host.send(&url, &config.token, &body) {
        Ok(answer) => answer,
        Err(failure) => {
            log_failure(host, failure);
            host.status("send_failed", &[]);
            return Err(Failed::Send);
        }
    };
    let parsed = match parse_answer(answer.status, &answer.body) {
        Ok(parsed) => parsed,
        Err(AnswerError::Unavailable { .. }) => {
            host.log("music assistant: the server is unavailable");
            host.status("unavailable", &[]);
            return Err(Failed::Unavailable);
        }
        Err(AnswerError::Status(status)) => {
            host.log(&format!("music assistant: HTTP {status}"));
            host.status("send_failed_status", &[status.to_string()]);
            return Err(Failed::Http(status));
        }
        Err(AnswerError::Invalid) => {
            host.log("music assistant: unreadable answer");
            host.status("invalid_answer", &[]);
            return Err(Failed::Invalid);
        }
    };
    let profile_after = host.profile();
    let now_song_after = host.now_song();
    if profile_before != profile_after || now_song_before.as_ref().map(|s| &s.id) != now_song_after.as_ref().map(|s| &s.id) {
        host.status("stale", &[]);
        return Err(Failed::Stale);
    }
    let cache_song = song.map(|s| s.id.clone()).or_else(|| now_song_after.map(|s| s.id));
    if let (Some(profile), Some(song_id)) = (profile_after, cache_song.filter(|id| !id.is_empty())) {
        *cache = Some(Cached { profile, song_id, answer: parsed, at: host.now() });
    }
    host.status("answered", &[]);
    Ok(())
}

fn tell(host: &dyn Host, result: Result<(), Failed>) {
    match result {
        Ok(()) => host.notice(notices::Tone::Info, "answer_ready", &[]),
        Err(Failed::NotConfigured) => host.notice(notices::Tone::Problem, "not_configured", &[]),
        Err(Failed::EmptyQuestion) => host.notice(notices::Tone::Problem, "enter_question", &[]),
        Err(Failed::Stale) => host.notice(notices::Tone::Problem, "stale", &[]),
        Err(Failed::Unavailable) => host.notice(notices::Tone::Problem, "unavailable", &[]),
        Err(Failed::Invalid) => host.notice(notices::Tone::Problem, "invalid_answer", &[]),
        Err(Failed::Send | Failed::Http(_)) => host.notice(notices::Tone::Problem, "failed", &[]),
    }
}

fn info_for(cache: Option<&Cached>, profile: &str, song_id: &str, now: Instant) -> Vec<InfoLine> {
    let Some(cached) = cache.filter(|c| c.valid(profile, song_id, now)) else {
        return Vec::new();
    };
    let mut lines = Vec::with_capacity(2 + cached.answer.sources.len());
    if !cached.answer.answer.is_empty() {
        lines.push(InfoLine { words: cached.answer.answer.clone(), link: None });
    }
    if cached.answer.partial {
        lines.push(InfoLine { words: "The answer is partial".into(), link: None });
    }
    for source in &cached.answer.sources {
        lines.push(InfoLine { words: if source.title.is_empty() { source.url.clone() } else { source.title.clone() }, link: Some(source.url.clone()) });
    }
    lines
}

fn ready_status(host: &dyn Host) {
    let config = host.config();
    host.status(if config.endpoint.is_some() && !config.token.is_empty() { "ready" } else { "not_configured" }, &[]);
}

fn song_of(item: &Item) -> Option<&Song> {
    match item {
        Item::Song(song) => Some(song),
        _ => None,
    }
}

#[derive(Default)]
struct MusicAssistant {
    cache: Option<Cached>,
}

impl Lifecycle for MusicAssistant {
    fn start(&mut self) {
        ready_status(&Nori);
    }

    fn changed(&mut self, _row: String, _value: RowValue) {
        ready_status(&Nori);
    }

    fn action(&mut self, id: String) {
        if id != ASK {
            return;
        }
        let question = text_of(rows::get(QUESTION));
        let song = Nori.now_song();
        tell(&Nori, ask(&Nori, &mut self.cache, &question, song.as_ref()));
    }
}

impl Slots for MusicAssistant {
    fn menu(&mut self, action: String, items: Vec<Item>) {
        if action != "ask_song" {
            return;
        }
        let Some(song) = items.iter().find_map(song_of) else { return };
        tell(&Nori, ask(&Nori, &mut self.cache, PRESET_QUESTION, Some(song)));
    }

    fn song_info(&mut self, song: Song) -> Vec<InfoLine> {
        let Some(profile) = Nori.profile() else { return Vec::new() };
        info_for(self.cache.as_ref(), &profile, &song.id, Instant::now())
    }
}

const ROWS: &[Row] = &[
    Row::new("note", RowKind::Note),
    Row::new("server", RowKind::Section),
    Row::new(ORIGIN, RowKind::Text).hint("origin_hint").glyph(Glyph::Globe),
    Row::new(TOKEN, RowKind::Secret).hint("token_hint").glyph(Glyph::Key),
    Row::switch(WEB_SEARCH, false).hint("web_hint").glyph(Glyph::Search),
    Row::new("ask_section", RowKind::Section),
    Row::new(QUESTION, RowKind::Text).hint("question_hint").glyph(Glyph::Info),
    Row::new(ASK, RowKind::Action).hint("ask_hint").glyph(Glyph::Sparkle),
    Row::new(STATUS, RowKind::Status).glyph(Glyph::Info),
];

const MANIFEST: Manifest = Manifest {
    net: &["*", "lan"],
    rows: ROWS,
    menu: &[MenuAction::new("ask_song", Glyph::Sparkle, &[ItemKind::Song])],
    places: &[Place::SongInfo],
    permissions: &[Permission::PlaybackRead],
    category: Category::Playback,
    ..Manifest::new("fm.nori.personal.music-assistant")
};

nori_plugin_sdk::plugin!(MusicAssistant, MANIFEST, lifecycle, slots);

#[cfg(test)]
mod tests {
    use super::*;
    use nori_plugin_sdk::types::Explicit;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    fn song(id: &str) -> Song {
        Song {
            id: id.into(),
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

    fn config(web_search: bool) -> Config {
        Config { endpoint: Some("https://octo.example/api/nori/assistant/ask".into()), token: "pairing-token".into(), web_search }
    }

    #[derive(Default)]
    struct Sent {
        url: String,
        token: String,
        body: String,
    }

    struct FakeHost {
        config: RefCell<Config>,
        profiles: RefCell<VecDeque<Option<String>>>,
        now_songs: RefCell<VecDeque<Option<Song>>>,
        instant: Instant,
        answers: RefCell<VecDeque<Result<HttpAnswer, SendFailure>>>,
        sent: RefCell<Vec<Sent>>,
        statuses: RefCell<Vec<(String, Vec<String>)>>,
        notices: RefCell<Vec<(notices::Tone, String)>>,
        logs: RefCell<Vec<String>>,
    }

    impl Default for FakeHost {
        fn default() -> FakeHost {
            FakeHost {
                config: RefCell::new(config(false)),
                profiles: RefCell::new(VecDeque::from([Some("p1".into())])),
                now_songs: RefCell::new(VecDeque::from([Some(song("now"))])),
                instant: Instant::now(),
                answers: RefCell::new(VecDeque::from([Ok(HttpAnswer {
                    status: 200,
                    body: br#"{"answer":"It is a song.","sources":[],"partial":false}"#.to_vec(),
                })])),
                sent: Default::default(),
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

        fn with_profiles(self, profiles: Vec<Option<String>>) -> FakeHost {
            *self.profiles.borrow_mut() = profiles.into();
            self
        }

        fn with_now_songs(self, songs: Vec<Option<Song>>) -> FakeHost {
            *self.now_songs.borrow_mut() = songs.into();
            self
        }

        fn with_answers(self, answers: Vec<Result<HttpAnswer, SendFailure>>) -> FakeHost {
            *self.answers.borrow_mut() = answers.into();
            self
        }

        fn body(&self, at: usize) -> Json {
            serde_json::from_str(&self.sent.borrow()[at].body).unwrap()
        }
    }

    impl Host for FakeHost {
        fn config(&self) -> Config {
            self.config.borrow().clone()
        }

        fn profile(&self) -> Option<String> {
            let mut profiles = self.profiles.borrow_mut();
            if profiles.len() > 1 {
                profiles.pop_front().unwrap()
            } else {
                profiles.front().cloned().flatten()
            }
        }

        fn now_song(&self) -> Option<Song> {
            let mut songs = self.now_songs.borrow_mut();
            if songs.len() > 1 {
                songs.pop_front().unwrap()
            } else {
                songs.front().cloned().flatten()
            }
        }

        fn now(&self) -> Instant {
            self.instant
        }

        fn send(&self, url: &str, token: &str, body: &str) -> Result<HttpAnswer, SendFailure> {
            self.sent.borrow_mut().push(Sent { url: url.into(), token: token.into(), body: body.into() });
            self.answers.borrow_mut().pop_front().unwrap_or_else(|| Ok(HttpAnswer { status: 200, body: br#"{"answer":"ok","sources":[],"partial":false}"#.to_vec() }))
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
        assert_eq!(endpoint("https://octo.example", ROUTE).as_deref(), Some("https://octo.example/api/nori/assistant/ask"));
        assert_eq!(endpoint("https://octo.example/", ROUTE).as_deref(), Some("https://octo.example/api/nori/assistant/ask"));
        assert_eq!(endpoint("https://octo.example/api/nori/assistant/ask", ROUTE).as_deref(), Some("https://octo.example/api/nori/assistant/ask"));
        assert_eq!(endpoint("https://octo.example/api/nori/assistant/ask/", ROUTE).as_deref(), Some("https://octo.example/api/nori/assistant/ask"));
        assert_eq!(endpoint("http://10.0.0.2:8080", ROUTE).as_deref(), Some("http://10.0.0.2:8080/api/nori/assistant/ask"));
        assert_eq!(endpoint("", ROUTE), None);
        assert_eq!(endpoint("octo.example", ROUTE), None);
        assert_eq!(endpoint("https://octo example", ROUTE), None);
    }

    #[test]
    fn web_search_is_off_unless_the_switch_is_on() {
        assert!(!web_search_of(None));
        assert!(!web_search_of(Some(RowValue::Switch(false))));
        assert!(web_search_of(Some(RowValue::Switch(true))));
    }

    #[test]
    fn the_request_has_only_the_bounded_question_song_fields_and_web_flag() {
        let host = FakeHost::default();
        let mut cache = None;
        ask(&host, &mut cache, "  What is this?  ", Some(&song("target"))).unwrap();
        let sent = host.sent.borrow();
        assert_eq!(sent[0].url, "https://octo.example/api/nori/assistant/ask");
        assert_eq!(sent[0].token, "pairing-token");
        let body = host.body(0);
        assert_eq!(body["question"], "What is this?");
        assert_eq!(body["webSearch"], false);
        assert_eq!(body["song"]["id"], "target");
        assert_eq!(body["song"]["title"], "One");
        assert_eq!(body["song"]["artist"], "Ada");
        assert_eq!(body["song"]["album"], "First");
        assert!(body.get("lyrics").is_none());
        assert!(body.get("history").is_none());
        assert!(body.get("filename").is_none());
        assert!(body.get("token").is_none());
    }

    #[test]
    fn long_questions_and_song_text_are_bounded() {
        let long = song("i".repeat(1_000).as_str());
        let body: Json = serde_json::from_str(&ask_body(&"q".repeat(5_000), true, Some(&long))).unwrap();
        assert!(body["question"].as_str().unwrap().chars().count() <= MAX_QUESTION);
        assert!(body["song"]["id"].as_str().unwrap().chars().count() <= MAX_SONG_ID);
        assert!(body["song"]["title"].as_str().unwrap().chars().count() <= MAX_SONG_TEXT);
        assert_eq!(body["webSearch"], true);
    }

    #[test]
    fn a_200_answer_keeps_only_plain_http_sources() {
        let body = br#"{
            "answer":"Listen to this.",
            "sources":[
                {"id":"1","title":"Good","url":"https://example.com/a"},
                {"id":"2","title":"Also","url":"http://example.com/b"},
                {"id":"3","title":"Bad","url":"javascript:alert(1)"},
                {"id":"4","title":"Bad","url":"ftp://example.com/a"},
                {"id":"5","title":"Bad","url":"https://exa mple.com/a"},
                {"id":"6","title":"Bad","url":"//example.com/a"},
                {"id":"7","title":"No url"}
            ],
            "partial":true
        }"#;
        let answer = parse_answer(200, body).unwrap();
        assert_eq!(answer.answer, "Listen to this.");
        assert_eq!(answer.sources.len(), 2);
        assert_eq!(answer.sources[0].url, "https://example.com/a");
        assert_eq!(answer.sources[1].url, "http://example.com/b");
        assert!(answer.partial);
    }

    #[test]
    fn sources_are_capped_in_count_and_length() {
        let sources: Vec<String> = (0..20)
            .map(|i| format!(r#"{{"id":"{0}","title":"{1}","url":"https://example.com/{0}"}}"#, i, "t".repeat(500)))
            .collect();
        let body = format!(r#"{{"answer":"a","sources":[{}],"partial":false}}"#, sources.join(","));
        let answer = parse_answer(200, body.as_bytes()).unwrap();
        assert_eq!(answer.sources.len(), MAX_SOURCES);
        assert!(answer.sources.iter().all(|s| s.title.chars().count() <= MAX_SOURCE_TITLE));
        assert!(answer.sources.iter().all(|s| s.id.chars().count() <= MAX_SOURCE_ID));

        let long_url = format!(r#"{{"answer":"a","sources":[{{"id":"1","title":"t","url":"https://example.com/{}"}}],"partial":false}}"#, "x".repeat(MAX_SOURCE_URL));
        let answer = parse_answer(200, long_url.as_bytes()).unwrap();
        assert!(answer.sources.is_empty());
    }

    #[test]
    fn a_503_is_an_unavailable_answer_without_logging_its_body() {
        let host = FakeHost::default().with_answers(vec![Ok(HttpAnswer { status: 503, body: br#"{"error":"busy","reason":"try later"}"#.to_vec() })]);
        let mut cache = None;
        let result = ask(&host, &mut cache, "question", Some(&song("s1")));
        assert_eq!(result, Err(Failed::Unavailable));
        assert!(cache.is_none());
        assert_eq!(host.statuses.borrow().last().map(|s| s.0.as_str()), Some("unavailable"));
        assert!(host.logs.borrow().iter().all(|line| !line.contains("busy") && !line.contains("try later")));

        assert_eq!(
            parse_answer(503, br#"{"error":"busy","reason":"try later"}"#),
            Err(AnswerError::Unavailable { error: "busy".into(), reason: "try later".into() })
        );
    }

    #[test]
    fn an_unreadable_or_unexpected_answer_is_reported_without_a_body_in_the_log() {
        let host = FakeHost::default().with_answers(vec![
            Ok(HttpAnswer { status: 200, body: b"not json".to_vec() }),
            Ok(HttpAnswer { status: 500, body: b"private server text".to_vec() }),
        ]);
        let mut cache = None;
        assert_eq!(ask(&host, &mut cache, "question", Some(&song("s1"))), Err(Failed::Invalid));
        assert_eq!(ask(&host, &mut cache, "question", Some(&song("s1"))), Err(Failed::Http(500)));
        assert!(host.logs.borrow().iter().all(|line| !line.contains("private server text")));
    }

    #[test]
    fn answers_are_cached_only_for_their_profile_and_song_and_briefly() {
        let host = FakeHost::default();
        let mut cache = None;
        ask(&host, &mut cache, PRESET_QUESTION, Some(&song("target"))).unwrap();
        let cached = cache.as_ref().unwrap();
        assert!(cached.valid("p1", "target", host.instant));
        assert!(!cached.valid("p2", "target", host.instant));
        assert!(!cached.valid("p1", "other", host.instant));
        assert!(!cached.valid("p1", "target", host.instant + CACHE_TTL));

        let lines = info_for(cache.as_ref(), "p1", "target", host.instant);
        assert!(!lines.is_empty());
        assert_eq!(lines[0].words, "It is a song.");
        assert!(info_for(cache.as_ref(), "p2", "target", host.instant).is_empty());
        assert!(info_for(cache.as_ref(), "p1", "other", host.instant).is_empty());
        assert!(info_for(cache.as_ref(), "p1", "target", host.instant + CACHE_TTL).is_empty());
    }

    #[test]
    fn a_response_is_rejected_when_the_profile_or_current_song_changed() {
        let profile_host = FakeHost::default().with_profiles(vec![Some("p1".into()), Some("p2".into())]);
        let mut cache = None;
        assert_eq!(ask(&profile_host, &mut cache, PRESET_QUESTION, Some(&song("target"))), Err(Failed::Stale));
        assert!(cache.is_none());
        assert_eq!(profile_host.statuses.borrow().last().map(|s| s.0.as_str()), Some("stale"));

        let song_host = FakeHost::default().with_now_songs(vec![Some(song("now")), Some(song("other"))]);
        let mut cache = None;
        assert_eq!(ask(&song_host, &mut cache, PRESET_QUESTION, Some(&song("target"))), Err(Failed::Stale));
        assert!(cache.is_none());
    }

    #[test]
    fn an_empty_question_or_missing_configuration_sends_nothing() {
        let host = FakeHost::default().with_config(Config { endpoint: None, token: String::new(), web_search: false });
        let mut cache = None;
        assert_eq!(ask(&host, &mut cache, "question", Some(&song("s1"))), Err(Failed::NotConfigured));
        assert!(host.sent.borrow().is_empty());

        let host = FakeHost::default();
        assert_eq!(ask(&host, &mut cache, "   ", Some(&song("s1"))), Err(Failed::EmptyQuestion));
        assert!(host.sent.borrow().is_empty());
    }

    #[test]
    fn details_lines_expose_validated_source_links() {
        let answer = Answer {
            answer: "Listen.".into(),
            sources: vec![Source { id: "1".into(), title: "Source".into(), url: "https://example.com/a".into() }],
            partial: true,
        };
        let cached = Cached { profile: "p1".into(), song_id: "s1".into(), answer, at: Instant::now() };
        let lines = info_for(Some(&cached), "p1", "s1", Instant::now());
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].words, "Listen.");
        assert_eq!(lines[1].words, "The answer is partial");
        assert_eq!(lines[2].words, "Source");
        assert_eq!(lines[2].link.as_deref(), Some("https://example.com/a"));
    }

    #[test]
    fn the_token_is_a_bearer_credential() {
        let headers = headers("pairing-token");
        assert_eq!(headers[0].name, "Content-Type");
        assert_eq!(headers[1].name, "Authorization");
        assert_eq!(headers[1].value, "Bearer pairing-token");
    }
}
