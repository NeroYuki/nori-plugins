//! Lyrics controls: turns lyrics on or off on the listener's own Octo-Fiesta server, from one switch,
//! and refreshes the server's value on demand. It never processes lyrics, never runs a timer, and never
//! uses the Subsonic API. The server address and scoped token are the same pairing credentials the other
//! personal plugins use; the token is kept in a Secret row and is never logged.

use nori_plugin_sdk::types::Value as RowValue;
use nori_plugin_sdk::{http, log, notices, rows, Category, Glyph, Lifecycle, Manifest, Row, RowKind};
use serde_json::{json, Value as Json};

const ROUTE: &str = "/api/nori/lyrics/preferences";
const TIMEOUT_MS: u32 = 4_000;

const ORIGIN: &str = "origin";
const TOKEN: &str = "token";
const ENABLED: &str = "enabled";
const STATUS: &str = "status";
const REFRESH: &str = "refresh";

const MAX_REASON: usize = 300;

/// The configured rows, read only when a request is made.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Config {
    endpoint: Option<String>,
    token: String,
}

fn text_of(value: Option<RowValue>) -> String {
    match value {
        Some(RowValue::Text(s)) => s.trim().to_string(),
        _ => String::new(),
    }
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
    Config { endpoint: endpoint(&text_of(rows::get(ORIGIN)), ROUTE), token: text_of(rows::get(TOKEN)) }
}

fn bounded_text(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

fn preference_body(enabled: bool) -> String {
    json!({ "enabled": enabled }).to_string()
}

fn headers(token: &str) -> Vec<nori_plugin_sdk::types::Header> {
    vec![
        nori_plugin_sdk::types::Header { name: "Content-Type".into(), value: "application/json".into() },
        nori_plugin_sdk::types::Header { name: "Authorization".into(), value: format!("Bearer {token}") },
    ]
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum AnswerError {
    Unavailable { error: String, reason: String },
    Status(u16),
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Failed {
    NotConfigured,
    Unavailable,
    Invalid,
    Send,
    Http(u16),
}

/// A 200 `{enabled}` answer, or a 503 refusal. The body is never logged.
fn parse_enabled(status: u16, body: &[u8]) -> Result<bool, AnswerError> {
    if status == 200 {
        let Ok(value) = serde_json::from_slice::<Json>(body) else { return Err(AnswerError::Invalid) };
        value.get("enabled").and_then(Json::as_bool).ok_or(AnswerError::Invalid)
    } else if status == 503 {
        let value = serde_json::from_slice::<Json>(body).ok();
        let error = value.as_ref().and_then(|v| v.get("error")).and_then(Json::as_str).map(|s| bounded_text(s, MAX_REASON)).unwrap_or_default();
        let reason = value.as_ref().and_then(|v| v.get("reason")).and_then(Json::as_str).map(|s| bounded_text(s, MAX_REASON)).unwrap_or_default();
        Err(AnswerError::Unavailable { error, reason })
    } else {
        Err(AnswerError::Status(status))
    }
}

/// What the plugin asks of nori, behind a trait so unit tests answer it.
trait Host {
    fn config(&self) -> Config;
    fn send(&self, method: http::Method, url: &str, token: &str, body: Option<&str>) -> Result<HttpAnswer, SendFailure>;
    fn set_switch(&self, on: bool);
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

    fn send(&self, method: http::Method, url: &str, token: &str, body: Option<&str>) -> Result<HttpAnswer, SendFailure> {
        let request = http::Request {
            method,
            url: url.to_string(),
            headers: headers(token),
            body: body.map(|body| body.as_bytes().to_vec()),
            timeout_ms: Some(TIMEOUT_MS),
        };
        http::fetch(&request).map(|answer| HttpAnswer { status: answer.status, body: answer.body }).map_err(|e| match e.kind {
            nori_plugin_sdk::types::ErrorKind::Timeout => SendFailure::Timeout,
            nori_plugin_sdk::types::ErrorKind::Network => SendFailure::Network,
            _ => SendFailure::Other,
        })
    }

    fn set_switch(&self, on: bool) {
        rows::set(&[(ENABLED.to_string(), RowValue::Switch(on))]);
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

fn log_failure(host: &dyn Host, failure: SendFailure) {
    host.log(match failure {
        SendFailure::Timeout => "lyrics controls: request timed out",
        SendFailure::Network => "lyrics controls: network error",
        SendFailure::Other => "lyrics controls: request failed",
    });
}

fn configured(host: &dyn Host) -> Result<(String, String), Failed> {
    let config = host.config();
    let Some(url) = config.endpoint else {
        host.status("not_configured", &[]);
        return Err(Failed::NotConfigured);
    };
    if config.token.is_empty() {
        host.status("not_configured", &[]);
        return Err(Failed::NotConfigured);
    }
    Ok((url, config.token))
}

fn setting_status(host: &dyn Host, enabled: bool) {
    host.status(if enabled { "on" } else { "off" }, &[]);
}

/// Sends the user's switch change. On any failure the switch goes back to what it showed before, so the
/// page never claims the server accepted a change it did not.
fn set_preference(host: &dyn Host, enabled: bool) -> Result<(), Failed> {
    let (url, token) = configured(host)?;
    let body = preference_body(enabled);
    let answer = match host.send(http::Method::Post, &url, &token, Some(&body)) {
        Ok(answer) => answer,
        Err(failure) => {
            log_failure(host, failure);
            host.set_switch(!enabled);
            host.status("send_failed", &[]);
            return Err(Failed::Send);
        }
    };
    match parse_enabled(answer.status, &answer.body) {
        Ok(accepted) => {
            host.set_switch(accepted);
            setting_status(host, accepted);
            Ok(())
        }
        Err(AnswerError::Unavailable { .. }) => {
            host.log("lyrics controls: the server is unavailable");
            host.set_switch(!enabled);
            host.status("unavailable", &[]);
            Err(Failed::Unavailable)
        }
        Err(AnswerError::Status(status)) => {
            host.log(&format!("lyrics controls: HTTP {status}"));
            host.set_switch(!enabled);
            host.status("send_failed_status", &[status.to_string()]);
            Err(Failed::Http(status))
        }
        Err(AnswerError::Invalid) => {
            host.log("lyrics controls: unreadable answer");
            host.set_switch(!enabled);
            host.status("invalid_answer", &[]);
            Err(Failed::Invalid)
        }
    }
}

/// Reads the server's value without changing it. This is the only GET the plugin makes.
fn refresh(host: &dyn Host) -> Result<(), Failed> {
    let (url, token) = configured(host)?;
    let answer = match host.send(http::Method::Get, &url, &token, None) {
        Ok(answer) => answer,
        Err(failure) => {
            log_failure(host, failure);
            host.status("send_failed", &[]);
            return Err(Failed::Send);
        }
    };
    match parse_enabled(answer.status, &answer.body) {
        Ok(enabled) => {
            host.set_switch(enabled);
            setting_status(host, enabled);
            Ok(())
        }
        Err(AnswerError::Unavailable { .. }) => {
            host.log("lyrics controls: the server is unavailable");
            host.status("unavailable", &[]);
            Err(Failed::Unavailable)
        }
        Err(AnswerError::Status(status)) => {
            host.log(&format!("lyrics controls: HTTP {status}"));
            host.status("send_failed_status", &[status.to_string()]);
            Err(Failed::Http(status))
        }
        Err(AnswerError::Invalid) => {
            host.log("lyrics controls: unreadable answer");
            host.status("invalid_answer", &[]);
            Err(Failed::Invalid)
        }
    }
}

fn tell(host: &dyn Host, result: Result<(), Failed>, words: &str) {
    match result {
        Ok(()) => host.notice(notices::Tone::Info, words, &[]),
        Err(Failed::NotConfigured) => host.notice(notices::Tone::Problem, "not_configured", &[]),
        Err(Failed::Unavailable) => host.notice(notices::Tone::Problem, "unavailable", &[]),
        Err(Failed::Invalid) => host.notice(notices::Tone::Problem, "invalid_answer", &[]),
        Err(Failed::Send | Failed::Http(_)) => host.notice(notices::Tone::Problem, "failed", &[]),
    }
}

fn ready_status(host: &dyn Host) {
    let config = host.config();
    host.status(if config.endpoint.is_some() && !config.token.is_empty() { "ready" } else { "not_configured" }, &[]);
}

#[derive(Default)]
struct LyricsControls;

impl Lifecycle for LyricsControls {
    fn start(&mut self) {
        ready_status(&Nori);
    }

    fn changed(&mut self, row: String, value: RowValue) {
        if row != ENABLED {
            ready_status(&Nori);
            return;
        }
        if let RowValue::Switch(enabled) = value {
            if let Err(failed) = set_preference(&Nori, enabled) {
                let words = match failed {
                    Failed::NotConfigured => "not_configured",
                    Failed::Unavailable => "unavailable",
                    Failed::Invalid => "invalid_answer",
                    Failed::Send | Failed::Http(_) => "save_failed",
                };
                notices::show(notices::Tone::Problem, words, &[]);
            }
        }
    }

    fn action(&mut self, id: String) {
        if id == REFRESH {
            tell(&Nori, refresh(&Nori), "refreshed");
        }
    }
}

const ROWS: &[Row] = &[
    Row::new("note", RowKind::Note),
    Row::new("server", RowKind::Section),
    Row::new(ORIGIN, RowKind::Text).hint("origin_hint").glyph(Glyph::Globe),
    Row::new(TOKEN, RowKind::Secret).hint("token_hint").glyph(Glyph::Key),
    Row::switch(ENABLED, false).hint("enabled_hint").glyph(Glyph::Info),
    Row::new(REFRESH, RowKind::Action).hint("refresh_hint").glyph(Glyph::Search),
    Row::new(STATUS, RowKind::Status).glyph(Glyph::Info),
];

const MANIFEST: Manifest = Manifest {
    net: &["*", "lan"],
    rows: ROWS,
    category: Category::Playback,
    ..Manifest::new("fm.nori.personal.lyrics-controls")
};

nori_plugin_sdk::plugin!(LyricsControls, MANIFEST, lifecycle);

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    fn config() -> Config {
        Config { endpoint: Some("https://octo.example/api/nori/lyrics/preferences".into()), token: "pairing-token".into() }
    }

    struct Sent {
        method: http::Method,
        url: String,
        token: String,
        body: Option<String>,
    }

    struct FakeHost {
        config: RefCell<Config>,
        answers: RefCell<VecDeque<Result<HttpAnswer, SendFailure>>>,
        sent: RefCell<Vec<Sent>>,
        switches: RefCell<Vec<bool>>,
        statuses: RefCell<Vec<(String, Vec<String>)>>,
        notices: RefCell<Vec<(notices::Tone, String)>>,
        logs: RefCell<Vec<String>>,
    }

    impl Default for FakeHost {
        fn default() -> FakeHost {
            FakeHost {
                config: RefCell::new(config()),
                answers: RefCell::new(VecDeque::from([Ok(HttpAnswer { status: 200, body: br#"{"enabled":true}"#.to_vec() })])),
                sent: Default::default(),
                switches: Default::default(),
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

        fn with_answers(self, answers: Vec<Result<HttpAnswer, SendFailure>>) -> FakeHost {
            *self.answers.borrow_mut() = answers.into();
            self
        }

        fn body(&self, at: usize) -> Json {
            serde_json::from_str(self.sent.borrow()[at].body.as_deref().unwrap()).unwrap()
        }
    }

    impl Host for FakeHost {
        fn config(&self) -> Config {
            self.config.borrow().clone()
        }

        fn send(&self, method: http::Method, url: &str, token: &str, body: Option<&str>) -> Result<HttpAnswer, SendFailure> {
            self.sent.borrow_mut().push(Sent { method, url: url.into(), token: token.into(), body: body.map(str::to_string) });
            self.answers.borrow_mut().pop_front().unwrap_or_else(|| Ok(HttpAnswer { status: 200, body: br#"{"enabled":true}"#.to_vec() }))
        }

        fn set_switch(&self, on: bool) {
            self.switches.borrow_mut().push(on);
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
        assert_eq!(endpoint("https://octo.example", ROUTE).as_deref(), Some("https://octo.example/api/nori/lyrics/preferences"));
        assert_eq!(endpoint("https://octo.example/", ROUTE).as_deref(), Some("https://octo.example/api/nori/lyrics/preferences"));
        assert_eq!(endpoint("https://octo.example/api/nori/lyrics/preferences", ROUTE).as_deref(), Some("https://octo.example/api/nori/lyrics/preferences"));
        assert_eq!(endpoint("https://octo.example/api/nori/lyrics/preferences/", ROUTE).as_deref(), Some("https://octo.example/api/nori/lyrics/preferences"));
        assert_eq!(endpoint("http://10.0.0.2:8080", ROUTE).as_deref(), Some("http://10.0.0.2:8080/api/nori/lyrics/preferences"));
        assert_eq!(endpoint("", ROUTE), None);
        assert_eq!(endpoint("octo.example", ROUTE), None);
        assert_eq!(endpoint("https://octo example", ROUTE), None);
    }

    #[test]
    fn the_body_is_exactly_the_enabled_flag() {
        assert_eq!(preference_body(true), r#"{"enabled":true}"#);
        assert_eq!(preference_body(false), r#"{"enabled":false}"#);
    }

    #[test]
    fn a_switch_change_posts_and_follows_the_server_value() {
        let host = FakeHost::default().with_answers(vec![Ok(HttpAnswer { status: 200, body: br#"{"enabled":false}"#.to_vec() })]);
        set_preference(&host, true).unwrap();
        let sent = host.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].method, http::Method::Post);
        assert_eq!(sent[0].url, "https://octo.example/api/nori/lyrics/preferences");
        assert_eq!(sent[0].token, "pairing-token");
        assert_eq!(host.body(0), json!({"enabled": true}));
        assert_eq!(*host.switches.borrow(), vec![false]);
        assert_eq!(host.statuses.borrow().last().map(|s| s.0.as_str()), Some("off"));
    }

    #[test]
    fn an_explicit_refresh_gets_without_a_body_and_sets_the_switch() {
        let host = FakeHost::default();
        refresh(&host).unwrap();
        let sent = host.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].method, http::Method::Get);
        assert_eq!(sent[0].body, None);
        assert_eq!(sent[0].url, "https://octo.example/api/nori/lyrics/preferences");
        assert_eq!(*host.switches.borrow(), vec![true]);
        assert_eq!(host.statuses.borrow().last().map(|s| s.0.as_str()), Some("on"));
    }

    #[test]
    fn a_200_answer_must_have_a_boolean_enabled_field() {
        assert_eq!(parse_enabled(200, br#"{"enabled":true}"#), Ok(true));
        assert_eq!(parse_enabled(200, br#"{"enabled":false}"#), Ok(false));
        assert_eq!(parse_enabled(200, br#"{"enabled":"yes"}"#), Err(AnswerError::Invalid));
        assert_eq!(parse_enabled(200, b"not json"), Err(AnswerError::Invalid));
        assert_eq!(
            parse_enabled(503, br#"{"error":"busy","reason":"try later"}"#),
            Err(AnswerError::Unavailable { error: "busy".into(), reason: "try later".into() })
        );
        assert_eq!(parse_enabled(500, b"private body"), Err(AnswerError::Status(500)));
    }

    #[test]
    fn a_failed_save_puts_the_switch_back_and_does_not_log_the_body_or_token() {
        let host = FakeHost::default().with_answers(vec![
            Ok(HttpAnswer { status: 503, body: br#"{"error":"busy","reason":"private reason"}"#.to_vec() }),
            Ok(HttpAnswer { status: 500, body: b"private server text".to_vec() }),
            Err(SendFailure::Timeout),
        ]);
        assert_eq!(set_preference(&host, true), Err(Failed::Unavailable));
        assert_eq!(set_preference(&host, false), Err(Failed::Http(500)));
        assert_eq!(set_preference(&host, true), Err(Failed::Send));
        assert_eq!(*host.switches.borrow(), vec![false, true, false]);
        for line in host.logs.borrow().iter() {
            assert!(!line.contains("pairing-token"));
            assert!(!line.contains("private reason"));
            assert!(!line.contains("private server text"));
        }
    }

    #[test]
    fn a_failed_refresh_leaves_the_switch_alone() {
        let host = FakeHost::default().with_answers(vec![Err(SendFailure::Network)]);
        assert_eq!(refresh(&host), Err(Failed::Send));
        assert!(host.switches.borrow().is_empty());
        assert_eq!(host.statuses.borrow().last().map(|s| s.0.as_str()), Some("send_failed"));
    }

    #[test]
    fn missing_configuration_sends_nothing() {
        let host = FakeHost::default().with_config(Config { endpoint: None, token: String::new() });
        assert_eq!(set_preference(&host, true), Err(Failed::NotConfigured));
        assert_eq!(refresh(&host), Err(Failed::NotConfigured));
        assert!(host.sent.borrow().is_empty());
        assert_eq!(host.statuses.borrow().last().map(|s| s.0.as_str()), Some("not_configured"));
    }

    #[test]
    fn the_start_status_does_not_call_the_server() {
        let host = FakeHost::default();
        ready_status(&host);
        assert!(host.sent.borrow().is_empty());
        assert_eq!(host.statuses.borrow().last().map(|s| s.0.as_str()), Some("ready"));
    }

    #[test]
    fn the_token_is_a_bearer_credential() {
        let headers = headers("pairing-token");
        assert_eq!(headers[0].name, "Content-Type");
        assert_eq!(headers[1].name, "Authorization");
        assert_eq!(headers[1].value, "Bearer pairing-token");
    }
}
