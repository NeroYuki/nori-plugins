//! Resonance studio: generates a song from a style, lyrics, a duration and an optional seed on the
//! listener's own, manually configured Octo-Fiesta server, then saves it to the library when the server
//! says it is ready. It is HTTP only: it never uses the Subsonic API and never sees the account password.
//!
//! Every action is a row on the plugin's page. Nothing is sent until the listener taps one, and nothing
//! polls: checking a job, cancelling it, saving it and checking its import are separate taps. The server
//! address and scoped token are a trusted origin and a Secret row; the token is never logged, and the
//! saved job keeps only a fingerprint of the origin and token so a job made under another configuration
//! can never be operated from the new one.

use nori_plugin_sdk::types::{Header, Value as RowValue};
use nori_plugin_sdk::{http, log, notices, rows, store, Category, Glyph, Lifecycle, Manifest, Row, RowKind};
use serde_json::{json, Value as Json};

/// The API base under the configured origin.
const API_ROOT: &str = "/api/nori";
const GENERATION: &str = "generation";
const IMPORTS: &str = "imports";
const TIMEOUT_MS: u32 = 15_000;
const MAX_BODY: usize = 64 * 1024;

/// The request rows' bounds.
const MAX_STYLE: usize = 3_000;
const MAX_LYRICS: usize = 16_000;
const DURATION_MIN: u32 = 1;
const DURATION_MAX: u32 = 900;
const DEFAULT_DURATION: u32 = 120;
const DEFAULT_SEED: u64 = 42;
const MAX_SEED: u64 = 9_007_199_254_740_991;
const MAX_PHASE: usize = 64;

/// The rows' ids.
const ORIGIN: &str = "origin";
const TOKEN: &str = "token";
const STYLE: &str = "style";
const LYRICS: &str = "lyrics";
const DURATION: &str = "duration";
const SEED: &str = "seed";
const STATUS: &str = "status";
const GENERATE: &str = "generate";
const CHECK: &str = "check";
const CANCEL: &str = "cancel";
const SAVE: &str = "save";
const CHECK_IMPORT: &str = "check_import";

/// Where the saved job and its identity fingerprint live in the plugin's store.
const JOB_ID: &str = "job.id";
const JOB_ORIGIN: &str = "job.origin";
const JOB_BINDING: &str = "job.binding";
const JOB_STATE: &str = "job.state";
const JOB_PHASE: &str = "job.phase";
const JOB_PROGRESS: &str = "job.progress";
const JOB_IMPORT_ID: &str = "job.import_id";
const JOB_IMPORT_STATE: &str = "job.import_state";

/// The configured rows, read when a request is made.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Config {
    base: Option<String>,
    token: String,
}

/// The bounded request the rows describe. `seed` is none when the row holds something other than a
/// whole number; an empty row means the default seed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    style: String,
    lyrics: String,
    duration: u32,
    seed: Option<u64>,
}

fn text_of(value: Option<RowValue>) -> String {
    match value {
        Some(RowValue::Text(s)) => s.trim().to_string(),
        _ => String::new(),
    }
}

/// The trusted origin's API base, with `/api/nori` added once. A base pasted with the generation path
/// is accepted too, so the page needs only one address.
fn api_root(origin: &str) -> Option<String> {
    let base = origin.trim().trim_end_matches('/');
    if base.is_empty() || base.chars().any(char::is_whitespace) || !(base.starts_with("http://") || base.starts_with("https://")) {
        return None;
    }
    let lower = base.to_ascii_lowercase();
    if lower.ends_with("/api/nori/generation") {
        return Some(base[..base.len() - "/generation".len()].to_string());
    }
    if lower.ends_with(API_ROOT) {
        return Some(base.to_string());
    }
    Some(format!("{base}{API_ROOT}"))
}

fn config() -> Config {
    Config { base: api_root(&text_of(rows::get(ORIGIN))), token: text_of(rows::get(TOKEN)) }
}

/// The first `max` characters of `text`, after trimming its ends.
fn bounded_text(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

/// A level's duration, inside the row's bounds.
fn duration_of(value: Option<RowValue>) -> u32 {
    match value {
        Some(RowValue::Level(v)) if v.is_finite() => (v.round() as i64).clamp(DURATION_MIN as i64, DURATION_MAX as i64) as u32,
        _ => DEFAULT_DURATION,
    }
}

/// The seed row: an empty row is the default seed, a whole number is itself, anything else is refused.
fn seed_of(value: Option<RowValue>) -> Option<u64> {
    match value {
        Some(RowValue::Text(text)) => {
            let text = text.trim();
            if text.is_empty() {
                Some(DEFAULT_SEED)
            } else {
                text.parse::<u64>().ok().filter(|seed| *seed <= MAX_SEED)
            }
        }
        _ => Some(DEFAULT_SEED),
    }
}

fn request() -> Request {
    Request {
        style: bounded_text(&text_of(rows::get(STYLE)), MAX_STYLE),
        lyrics: bounded_text(&text_of(rows::get(LYRICS)), MAX_LYRICS),
        duration: duration_of(rows::get(DURATION)),
        seed: seed_of(rows::get(SEED)),
    }
}

fn request_body(request: &Request, seed: u64) -> String {
    json!({
        "style": &request.style,
        "lyrics": &request.lyrics,
        "duration": request.duration,
        "seed": seed,
    })
    .to_string()
}

fn headers(token: &str) -> Vec<Header> {
    vec![
        Header { name: "Content-Type".into(), value: "application/json".into() },
        Header { name: "Authorization".into(), value: format!("Bearer {token}") },
    ]
}

/// A generation state the server may report. Unknown words are refused rather than guessed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GenState {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl GenState {
    fn parse(word: &str) -> Option<GenState> {
        match word.trim().to_ascii_lowercase().as_str() {
            "starting" | "queued" | "pending" => Some(GenState::Queued),
            "running" => Some(GenState::Running),
            "succeeded" | "completed" | "done" => Some(GenState::Succeeded),
            "failed" | "interrupted" => Some(GenState::Failed),
            "cancelled" | "canceled" => Some(GenState::Cancelled),
            _ => None,
        }
    }

    fn word(self) -> &'static str {
        match self {
            GenState::Queued => "queued",
            GenState::Running => "running",
            GenState::Succeeded => "succeeded",
            GenState::Failed => "failed",
            GenState::Cancelled => "cancelled",
        }
    }

    fn active(self) -> bool {
        matches!(self, GenState::Queued | GenState::Running)
    }
}

/// An import job state. Only `ready` means the audio is in the library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImportState {
    Pending,
    Running,
    Ready,
    Failed,
}

impl ImportState {
    fn parse(word: &str) -> Option<ImportState> {
        match word.trim().to_ascii_lowercase().as_str() {
            "awaiting_upload" => Some(ImportState::Pending),
            "uploading" | "publishing" | "indexing" => Some(ImportState::Running),
            "ready" => Some(ImportState::Ready),
            "failed" => Some(ImportState::Failed),
            _ => None,
        }
    }

    fn word(self) -> &'static str {
        match self {
            ImportState::Pending => "awaiting_upload",
            ImportState::Running => "indexing",
            ImportState::Ready => "ready",
            ImportState::Failed => "failed",
        }
    }

    fn active(self) -> bool {
        matches!(self, ImportState::Pending | ImportState::Running)
    }
}

/// A saved generation job. The token itself is not kept: `binding` is a fingerprint of the origin and
/// token that made it, so another configuration cannot operate it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Job {
    id: String,
    origin: String,
    binding: String,
    state: Option<GenState>,
    phase: String,
    progress: Option<u32>,
    import_id: Option<String>,
    import_state: Option<ImportState>,
}

impl Job {
    fn active(&self) -> bool {
        self.state.is_some_and(GenState::active) || self.import_state.is_some_and(ImportState::active)
    }

    fn operable(&self, base: &str, token: &str) -> bool {
        !self.id.is_empty() && self.origin == base && self.binding == binding(base, token)
    }
}

/// A local identity fingerprint of the origin and token. It is not a credential: the token stays only in
/// its Secret row, and this lets a saved job notice that the configuration it was made under changed.
fn binding(base: &str, token: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in base.as_bytes().iter().chain(std::iter::once(&0u8)).chain(token.as_bytes()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn stored(host: &dyn Host, key: &str) -> Option<String> {
    host.store_get(key).and_then(|bytes| String::from_utf8(bytes).ok())
}

fn put(host: &dyn Host, key: &str, value: &str) -> Result<(), String> {
    host.store_set(key, value.as_bytes())
}

fn load_job(host: &dyn Host) -> Option<Job> {
    let id = stored(host, JOB_ID).unwrap_or_default();
    if !is_guid(&id) {
        return None;
    }
    let state = stored(host, JOB_STATE).and_then(|word| GenState::parse(&word));
    let progress = stored(host, JOB_PROGRESS).and_then(|word| word.parse::<u32>().ok()).map(|value| value.min(100));
    let import_id = stored(host, JOB_IMPORT_ID).filter(|id| is_import_id(id));
    let import_state = stored(host, JOB_IMPORT_STATE).and_then(|word| ImportState::parse(&word));
    Some(Job {
        id,
        origin: stored(host, JOB_ORIGIN).unwrap_or_default(),
        binding: stored(host, JOB_BINDING).unwrap_or_default(),
        state,
        phase: stored(host, JOB_PHASE).unwrap_or_default(),
        progress,
        import_id,
        import_state,
    })
}

fn save_job(host: &dyn Host, job: &Job) -> Result<(), String> {
    put(host, JOB_ID, &job.id)?;
    put(host, JOB_ORIGIN, &job.origin)?;
    put(host, JOB_BINDING, &job.binding)?;
    put(host, JOB_STATE, job.state.map(GenState::word).unwrap_or_default())?;
    put(host, JOB_PHASE, &job.phase)?;
    put(host, JOB_PROGRESS, &job.progress.map(|value| value.to_string()).unwrap_or_default())?;
    put(host, JOB_IMPORT_ID, job.import_id.as_deref().unwrap_or_default())?;
    put(host, JOB_IMPORT_STATE, job.import_state.map(ImportState::word).unwrap_or_default())?;
    Ok(())
}

/// Whether `id` is a canonical GUID: 8-4-4-4-12 hexadecimal digits.
fn is_guid(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(at, byte)| match at {
        8 | 13 | 18 | 23 => *byte == b'-',
        _ => byte.is_ascii_hexdigit(),
    })
}

fn is_import_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendFailure {
    Timeout,
    Network,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failed {
    NotConfigured,
    Send,
    Unavailable,
    Http(u16),
    Invalid,
    NoJob,
    OtherConfig,
    Busy,
    NotReady,
    NoImport,
    InvalidSeed,
}

/// What the plugin asks of nori, behind a trait so unit tests answer it.
trait Host {
    fn config(&self) -> Config;
    fn request(&self) -> Request;
    fn send(&self, method: http::Method, url: &str, token: &str, body: Option<&str>) -> Result<HttpResponse, SendFailure>;
    fn store_get(&self, key: &str) -> Option<Vec<u8>>;
    fn store_set(&self, key: &str, value: &[u8]) -> Result<(), String>;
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

    fn request(&self) -> Request {
        request()
    }

    fn send(&self, method: http::Method, url: &str, token: &str, body: Option<&str>) -> Result<HttpResponse, SendFailure> {
        let request = http::Request {
            method,
            url: url.to_string(),
            headers: headers(token),
            body: body.map(|body| body.as_bytes().to_vec()),
            timeout_ms: Some(TIMEOUT_MS),
        };
        http::fetch(&request).map(|answer| HttpResponse { status: answer.status, body: answer.body }).map_err(|e| match e.kind {
            nori_plugin_sdk::types::ErrorKind::Timeout => SendFailure::Timeout,
            nori_plugin_sdk::types::ErrorKind::Network => SendFailure::Network,
            _ => SendFailure::Other,
        })
    }

    fn store_get(&self, key: &str) -> Option<Vec<u8>> {
        store::get(key)
    }

    fn store_set(&self, key: &str, value: &[u8]) -> Result<(), String> {
        store::set(key, value).map_err(|e| e.detail)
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
        SendFailure::Timeout => "resonance studio: request timed out",
        SendFailure::Network => "resonance studio: network error",
        SendFailure::Other => "resonance studio: request failed",
    });
}

fn send(host: &dyn Host, method: http::Method, url: &str, token: &str, body: Option<&str>) -> Result<HttpResponse, Failed> {
    host.send(method, url, token, body).map_err(|failure| {
        log_failure(host, failure);
        Failed::Send
    })
}

fn status_failure(status: u16) -> Failed {
    if status == 503 {
        Failed::Unavailable
    } else {
        Failed::Http(status)
    }
}

/// A bounded JSON object, so a damaged or oversized answer is refused before it is read.
fn parse_object(body: &[u8]) -> Result<Json, Failed> {
    if body.len() > MAX_BODY {
        return Err(Failed::Invalid);
    }
    let value: Json = serde_json::from_slice(body).map_err(|_| Failed::Invalid)?;
    value.is_object().then_some(value).ok_or(Failed::Invalid)
}

fn guid_in(value: &Json) -> Option<String> {
    value.get("id").and_then(Json::as_str).filter(|id| is_guid(id)).map(str::to_string)
}

/// The generation job a `202 {id,state}` answer made.
fn parse_created(status: u16, body: &[u8]) -> Result<(String, GenState), Failed> {
    if status != 202 {
        return Err(status_failure(status));
    }
    let value = parse_object(body)?;
    let id = guid_in(&value).ok_or(Failed::Invalid)?;
    let state = value.get("state").and_then(Json::as_str).and_then(GenState::parse).ok_or(Failed::Invalid)?;
    Ok((id, state))
}

/// A phase as a short, control-free string.
fn bounded_phase(value: Option<&Json>) -> String {
    value.and_then(Json::as_str).map(|s| s.chars().filter(|c| !c.is_control()).take(MAX_PHASE).collect()).unwrap_or_default()
}

/// Progress as a percentage. A JSON float up to 1 is read as a 0..1 fraction; integers and larger
/// numbers are already percent.
fn bounded_progress(value: Option<&Json>) -> Option<u32> {
    let value = value?;
    let number = value.as_f64()?;
    if !number.is_finite() {
        return None;
    }
    let percent = if value.is_f64() && number <= 1.0 { number * 100.0 } else { number };
    Some((percent.round() as i64).clamp(0, 100) as u32)
}

/// A `200 {id,state,phase,progress}` answer.
fn parse_job(status: u16, body: &[u8]) -> Result<(String, GenState, String, Option<u32>), Failed> {
    if status != 200 {
        return Err(status_failure(status));
    }
    let value = parse_object(body)?;
    let id = guid_in(&value).ok_or(Failed::Invalid)?;
    let state = value.get("state").and_then(Json::as_str).and_then(GenState::parse).ok_or(Failed::Invalid)?;
    Ok((id, state, bounded_phase(value.get("phase")), bounded_progress(value.get("progress"))))
}

/// A `200`/`202 {id,state,...}` import job.
fn parse_import(status: u16, body: &[u8]) -> Result<(String, ImportState), Failed> {
    if !(status == 200 || status == 202) {
        return Err(status_failure(status));
    }
    let value = parse_object(body)?;
    let id = value.get("id").and_then(Json::as_str).filter(|id| is_import_id(id)).map(str::to_string).ok_or(Failed::Invalid)?;
    let state = value.get("state").and_then(Json::as_str).and_then(ImportState::parse).ok_or(Failed::Invalid)?;
    Ok((id, state))
}

fn notice_failure(host: &dyn Host, failed: Failed) {
    match failed {
        Failed::NotConfigured => host.notice(notices::Tone::Problem, "not_configured", &[]),
        Failed::Send => host.notice(notices::Tone::Problem, "send_failed", &[]),
        Failed::Unavailable => host.notice(notices::Tone::Problem, "unavailable", &[]),
        Failed::Http(status) => host.notice(notices::Tone::Problem, "send_failed_status", &[status.to_string()]),
        Failed::Invalid => host.notice(notices::Tone::Problem, "invalid_answer", &[]),
        Failed::NoJob => host.notice(notices::Tone::Problem, "no_job", &[]),
        Failed::OtherConfig => host.notice(notices::Tone::Problem, "other_config", &[]),
        Failed::Busy => host.notice(notices::Tone::Problem, "job_pending", &[]),
        Failed::NotReady => host.notice(notices::Tone::Problem, "generation_not_done", &[]),
        Failed::NoImport => host.notice(notices::Tone::Problem, "no_import", &[]),
        Failed::InvalidSeed => host.notice(notices::Tone::Problem, "invalid_seed", &[]),
    }
}

/// Logs a failure without the server's body or the token, then tells the listener.
fn report(host: &dyn Host, failed: Failed) {
    match failed {
        Failed::Unavailable => host.log("resonance studio: the server is unavailable"),
        Failed::Http(status) => host.log(&format!("resonance studio: HTTP {status}")),
        Failed::Invalid => host.log("resonance studio: unreadable or unexpected answer"),
        _ => {}
    }
    notice_failure(host, failed);
}

fn configured(host: &dyn Host) -> Result<(String, String), Failed> {
    let config = host.config();
    match (config.base, config.token) {
        (Some(base), token) if !token.is_empty() => Ok((base, token)),
        _ => {
            host.status("status_not_configured", &[]);
            Err(Failed::NotConfigured)
        }
    }
}

fn current_job(host: &dyn Host, base: &str, token: &str) -> Result<Job, Failed> {
    match load_job(host) {
        Some(job) if job.operable(base, token) => Ok(job),
        Some(_) => Err(Failed::OtherConfig),
        None => Err(Failed::NoJob),
    }
}

fn persist(host: &dyn Host, job: &Job) {
    if let Err(e) = save_job(host, job) {
        host.log(&format!("resonance studio: saving the job failed: {e}"));
    }
}

fn show_status(host: &dyn Host, job: Option<&Job>) {
    let Some(job) = job else {
        host.status("status_idle", &[]);
        return;
    };
    if let Some(import) = job.import_state {
        match import {
            ImportState::Pending => host.status("status_import_queued", &[]),
            ImportState::Running => host.status("status_importing", &[]),
            ImportState::Ready => host.status("status_in_library", &[]),
            ImportState::Failed => host.status("status_import_failed", &[]),
        }
        return;
    }
    match job.state {
        Some(GenState::Queued) => host.status("status_queued", &[]),
        Some(GenState::Running) => match job.progress {
            Some(progress) if job.phase.is_empty() => host.status("status_running", &[progress.to_string()]),
            Some(progress) => host.status("status_running_phase", &[job.phase.clone(), progress.to_string()]),
            None if job.phase.is_empty() => host.status("status_running_unknown", &[]),
            None => host.status("status_running_phase_unknown", std::slice::from_ref(&job.phase)),
        },
        Some(GenState::Succeeded) => host.status("status_generated", &[]),
        Some(GenState::Failed) => host.status("status_failed", &[]),
        Some(GenState::Cancelled) => host.status("status_cancelled", &[]),
        None => host.status("status_idle", &[]),
    }
}

/// Shows the saved job's status without calling the server. A job made under another address or token
/// is not shown as the current one.
fn show_saved_status(host: &dyn Host) {
    let config = host.config();
    match load_job(host) {
        Some(job) => match config.base.as_deref() {
            Some(base) if !config.token.is_empty() && job.operable(base, &config.token) => show_status(host, Some(&job)),
            _ => host.status("status_other_config", &[]),
        },
        None => {
            if config.base.is_some() && !config.token.is_empty() {
                host.status("status_idle", &[]);
            } else {
                host.status("status_not_configured", &[]);
            }
        }
    }
}

fn generate(host: &dyn Host) {
    let (base, token) = match configured(host) {
        Ok(configured) => configured,
        Err(failed) => {
            notice_failure(host, failed);
            return;
        }
    };
    if let Some(job) = load_job(host) {
        if job.operable(&base, &token) && job.active() {
            notice_failure(host, Failed::Busy);
            return;
        }
    }
    let request = host.request();
    let Some(seed) = request.seed else {
        notice_failure(host, Failed::InvalidSeed);
        return;
    };
    let body = request_body(&request, seed);
    let url = format!("{base}/{GENERATION}");
    let response = match send(host, http::Method::Post, &url, &token, Some(&body)) {
        Ok(response) => response,
        Err(failed) => {
            report(host, failed);
            return;
        }
    };
    match parse_created(response.status, &response.body) {
        Ok((id, state)) => {
            let job = Job {
                id,
                origin: base.clone(),
                binding: binding(&base, &token),
                state: Some(state),
                phase: String::new(),
                progress: None,
                import_id: None,
                import_state: None,
            };
            persist(host, &job);
            show_status(host, Some(&job));
        }
        Err(failed) => report(host, failed),
    }
}

fn check(host: &dyn Host) {
    let (base, token) = match configured(host) {
        Ok(configured) => configured,
        Err(failed) => {
            notice_failure(host, failed);
            return;
        }
    };
    let mut job = match current_job(host, &base, &token) {
        Ok(job) => job,
        Err(failed) => {
            notice_failure(host, failed);
            return;
        }
    };
    let url = format!("{base}/{GENERATION}/{}", job.id);
    let response = match send(host, http::Method::Get, &url, &token, None) {
        Ok(response) => response,
        Err(failed) => {
            report(host, failed);
            return;
        }
    };
    match parse_job(response.status, &response.body) {
        Ok((id, state, phase, progress)) if id == job.id => {
            job.state = Some(state);
            job.phase = phase;
            job.progress = progress;
            persist(host, &job);
            show_status(host, Some(&job));
        }
        Ok(_) => report(host, Failed::Invalid),
        Err(failed) => report(host, failed),
    }
}

fn cancel(host: &dyn Host) {
    let (base, token) = match configured(host) {
        Ok(configured) => configured,
        Err(failed) => {
            notice_failure(host, failed);
            return;
        }
    };
    let job = match current_job(host, &base, &token) {
        Ok(job) => job,
        Err(failed) => {
            notice_failure(host, failed);
            return;
        }
    };
    let url = format!("{base}/{GENERATION}/{}/cancel", job.id);
    let response = match send(host, http::Method::Post, &url, &token, None) {
        Ok(response) => response,
        Err(failed) => {
            report(host, failed);
            return;
        }
    };
    if (200..300).contains(&response.status) {
        host.notice(notices::Tone::Info, "cancel_requested", &[]);
    } else {
        report(host, status_failure(response.status));
    }
}

fn save(host: &dyn Host) {
    let (base, token) = match configured(host) {
        Ok(configured) => configured,
        Err(failed) => {
            notice_failure(host, failed);
            return;
        }
    };
    let mut job = match current_job(host, &base, &token) {
        Ok(job) => job,
        Err(failed) => {
            notice_failure(host, failed);
            return;
        }
    };
    if job.state != Some(GenState::Succeeded) {
        notice_failure(host, Failed::NotReady);
        return;
    }
    let url = format!("{base}/{GENERATION}/{}/save", job.id);
    let response = match send(host, http::Method::Post, &url, &token, None) {
        Ok(response) => response,
        Err(failed) => {
            report(host, failed);
            return;
        }
    };
    match parse_import(response.status, &response.body) {
        Ok((import_id, import_state)) => {
            job.import_id = Some(import_id);
            job.import_state = Some(import_state);
            persist(host, &job);
            show_status(host, Some(&job));
        }
        Err(failed) => report(host, failed),
    }
}

fn check_import(host: &dyn Host) {
    let (base, token) = match configured(host) {
        Ok(configured) => configured,
        Err(failed) => {
            notice_failure(host, failed);
            return;
        }
    };
    let mut job = match current_job(host, &base, &token) {
        Ok(job) => job,
        Err(failed) => {
            notice_failure(host, failed);
            return;
        }
    };
    let Some(import_id) = job.import_id.clone() else {
        notice_failure(host, Failed::NoImport);
        return;
    };
    let url = format!("{base}/{IMPORTS}/{import_id}");
    let response = match send(host, http::Method::Get, &url, &token, None) {
        Ok(response) => response,
        Err(failed) => {
            report(host, failed);
            return;
        }
    };
    match parse_import(response.status, &response.body) {
        Ok((id, import_state)) if id == import_id => {
            job.import_state = Some(import_state);
            persist(host, &job);
            show_status(host, Some(&job));
        }
        Ok(_) => report(host, Failed::Invalid),
        Err(failed) => report(host, failed),
    }
}

#[derive(Default)]
struct ResonanceStudio;

impl Lifecycle for ResonanceStudio {
    fn start(&mut self) {
        show_saved_status(&Nori);
    }

    fn changed(&mut self, _row: String, _value: RowValue) {
        show_saved_status(&Nori);
    }

    fn action(&mut self, id: String) {
        match id.as_str() {
            GENERATE => generate(&Nori),
            CHECK => check(&Nori),
            CANCEL => cancel(&Nori),
            SAVE => save(&Nori),
            CHECK_IMPORT => check_import(&Nori),
            _ => {}
        }
    }
}

const ROWS: &[Row] = &[
    Row::new("note", RowKind::Note),
    Row::new("server", RowKind::Section),
    Row::new(ORIGIN, RowKind::Text).hint("origin_hint").glyph(Glyph::Globe),
    Row::new(TOKEN, RowKind::Secret).hint("token_hint").glyph(Glyph::Key),
    Row::new("request", RowKind::Section),
    Row::new(STYLE, RowKind::Text).hint("style_hint").glyph(Glyph::Sparkle),
    Row::new(LYRICS, RowKind::Text).hint("lyrics_hint").glyph(Glyph::Info),
    Row::level(DURATION, DURATION_MIN as f64, DURATION_MAX as f64, 1.0, DEFAULT_DURATION as f64).hint("duration_hint").unit("seconds"),
    Row::new(SEED, RowKind::Text).hint("seed_hint").glyph(Glyph::Gauge),
    Row::new("actions", RowKind::Section),
    Row::new(GENERATE, RowKind::Action).hint("generate_hint").glyph(Glyph::Sparkle),
    Row::new(CHECK, RowKind::Action).glyph(Glyph::Search),
    Row::new(CANCEL, RowKind::Action).glyph(Glyph::Info),
    Row::new(SAVE, RowKind::Action).glyph(Glyph::Download),
    Row::new(CHECK_IMPORT, RowKind::Action).glyph(Glyph::Download),
    Row::new(STATUS, RowKind::Status).glyph(Glyph::Info),
];

const MANIFEST: Manifest = Manifest {
    net: &["*", "lan"],
    rows: ROWS,
    category: Category::Other,
    ..Manifest::new("fm.nori.personal.resonance-studio")
};

nori_plugin_sdk::plugin!(ResonanceStudio, MANIFEST, lifecycle);

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};

    const JOB: &str = "11111111-1111-4111-8111-111111111111";
    const IMPORT: &str = "22222222222242228222222222222222";

    fn config() -> Config {
        Config { base: Some("https://fiesta.example/api/nori".into()), token: "scoped-token".into() }
    }

    fn request() -> Request {
        Request { style: "ambient".into(), lyrics: "la la".into(), duration: 90, seed: Some(7) }
    }

    struct Sent {
        method: http::Method,
        url: String,
        token: String,
        body: Option<String>,
    }
    struct FakeHost {
        config: RefCell<Config>,
        request: RefCell<Request>,
        answers: RefCell<VecDeque<Result<HttpResponse, SendFailure>>>,
        sent: RefCell<Vec<Sent>>,
        store: RefCell<HashMap<String, Vec<u8>>>,
        statuses: RefCell<Vec<(String, Vec<String>)>>,
        notices: RefCell<Vec<(notices::Tone, String, Vec<String>)>>,
        logs: RefCell<Vec<String>>,
    }

    impl Default for FakeHost {
        fn default() -> FakeHost {
            FakeHost {
                config: RefCell::new(config()),
                request: RefCell::new(request()),
                answers: RefCell::new(VecDeque::new()),
                sent: Default::default(),
                store: Default::default(),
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

        fn with_request(self, request: Request) -> FakeHost {
            *self.request.borrow_mut() = request;
            self
        }

        fn with_answers(self, answers: Vec<Result<HttpResponse, SendFailure>>) -> FakeHost {
            *self.answers.borrow_mut() = answers.into();
            self
        }

        fn status(&self) -> Option<String> {
            self.statuses.borrow().last().map(|(words, _)| words.clone())
        }

        fn notice(&self) -> Option<String> {
            self.notices.borrow().last().map(|(_, words, _)| words.clone())
        }

        fn body(&self, at: usize) -> Json {
            serde_json::from_str(self.sent.borrow()[at].body.as_deref().unwrap()).unwrap()
        }
    }

    impl Host for FakeHost {
        fn config(&self) -> Config {
            self.config.borrow().clone()
        }

        fn request(&self) -> Request {
            self.request.borrow().clone()
        }

        fn send(&self, method: http::Method, url: &str, token: &str, body: Option<&str>) -> Result<HttpResponse, SendFailure> {
            self.sent.borrow_mut().push(Sent { method, url: url.into(), token: token.into(), body: body.map(str::to_string) });
            self.answers.borrow_mut().pop_front().unwrap_or(Ok(HttpResponse { status: 202, body: format!(r#"{{"id":"{JOB}","state":"queued"}}"#).into_bytes() }))
        }

        fn store_get(&self, key: &str) -> Option<Vec<u8>> {
            self.store.borrow().get(key).cloned()
        }

        fn store_set(&self, key: &str, value: &[u8]) -> Result<(), String> {
            self.store.borrow_mut().insert(key.into(), value.to_vec());
            Ok(())
        }

        fn status(&self, words: &str, args: &[String]) {
            self.statuses.borrow_mut().push((words.into(), args.to_vec()));
        }

        fn notice(&self, tone: notices::Tone, words: &str, args: &[String]) {
            self.notices.borrow_mut().push((tone, words.into(), args.to_vec()));
        }

        fn log(&self, line: &str) {
            self.logs.borrow_mut().push(line.into());
        }
    }

    fn ok(status: u16, body: String) -> Result<HttpResponse, SendFailure> {
        Ok(HttpResponse { status, body: body.into_bytes() })
    }

    #[test]
    fn api_roots_are_joined_once() {
        assert_eq!(api_root("https://fiesta.example").as_deref(), Some("https://fiesta.example/api/nori"));
        assert_eq!(api_root("https://fiesta.example/").as_deref(), Some("https://fiesta.example/api/nori"));
        assert_eq!(api_root("https://fiesta.example/api/nori").as_deref(), Some("https://fiesta.example/api/nori"));
        assert_eq!(api_root("https://fiesta.example/api/nori/").as_deref(), Some("https://fiesta.example/api/nori"));
        assert_eq!(api_root("https://fiesta.example/api/nori/generation").as_deref(), Some("https://fiesta.example/api/nori"));
        assert_eq!(api_root("http://10.0.0.2:8080").as_deref(), Some("http://10.0.0.2:8080/api/nori"));
        assert_eq!(api_root(""), None);
        assert_eq!(api_root("fiesta.example"), None);
        assert_eq!(api_root("https://fiesta example"), None);
    }

    #[test]
    fn the_request_is_bounded() {
        let long = Request {
            style: "s".repeat(MAX_STYLE + 100),
            lyrics: "l".repeat(MAX_LYRICS + 100),
            duration: 100_000,
            seed: Some(DEFAULT_SEED),
        };
        let bounded = Request {
            style: bounded_text(&long.style, MAX_STYLE),
            lyrics: bounded_text(&long.lyrics, MAX_LYRICS),
            duration: duration_of(Some(RowValue::Level(long.duration as f64))),
            seed: seed_of(Some(RowValue::Text(String::new()))),
        };
        assert_eq!(bounded.style.chars().count(), MAX_STYLE);
        assert_eq!(bounded.lyrics.chars().count(), MAX_LYRICS);
        assert_eq!(bounded.duration, DURATION_MAX);
        assert_eq!(bounded.seed, Some(DEFAULT_SEED));

        assert_eq!(duration_of(Some(RowValue::Level(0.0))), DURATION_MIN);
        assert_eq!(duration_of(Some(RowValue::Level(f64::NAN))), DEFAULT_DURATION);
        assert_eq!(duration_of(None), DEFAULT_DURATION);
        assert_eq!(seed_of(Some(RowValue::Text("  ".into()))), Some(DEFAULT_SEED));
        assert_eq!(seed_of(Some(RowValue::Text("123".into()))), Some(123));
        assert_eq!(seed_of(Some(RowValue::Text("no".into()))), None);
        assert_eq!(seed_of(None), Some(DEFAULT_SEED));
    }

    #[test]
    fn the_rows_hold_the_text_duration_and_seed_patterns() {
        let duration = ROWS.iter().find(|row| row.id == DURATION).unwrap();
        assert!(matches!(duration.kind, RowKind::Level));
        assert_eq!(duration.min, Some(DURATION_MIN as f64));
        assert_eq!(duration.max, Some(DURATION_MAX as f64));
        assert_eq!(duration.step, Some(1.0));
        assert_eq!(duration.default, Some(DEFAULT_DURATION as f64));

        assert!(matches!(ROWS.iter().find(|row| row.id == STYLE).unwrap().kind, RowKind::Text));
        assert!(matches!(ROWS.iter().find(|row| row.id == LYRICS).unwrap().kind, RowKind::Text));
        assert!(matches!(ROWS.iter().find(|row| row.id == SEED).unwrap().kind, RowKind::Text));
        assert!(MANIFEST.permissions.is_empty());
        assert!(MANIFEST.hooks.is_empty());
    }

    #[test]
    fn the_body_has_only_style_lyrics_duration_and_seed() {
        let body: Json = serde_json::from_str(&request_body(&request(), 7)).unwrap();
        assert_eq!(body["style"], "ambient");
        assert_eq!(body["lyrics"], "la la");
        assert_eq!(body["duration"], 90);
        assert_eq!(body["seed"], 7);
        assert!(body.get("token").is_none());
        assert!(body.get("origin").is_none());
    }

    #[test]
    fn generate_posts_and_saves_the_job_without_the_token() {
        let host = FakeHost::default().with_answers(vec![ok(202, format!(r#"{{"id":"{JOB}","state":"queued"}}"#))]);
        generate(&host);
        let sent = host.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].method, http::Method::Post);
        assert_eq!(sent[0].url, "https://fiesta.example/api/nori/generation");
        assert_eq!(sent[0].token, "scoped-token");
        assert_eq!(host.body(0), json!({"style":"ambient","lyrics":"la la","duration":90,"seed":7}));
        assert!(!sent[0].body.as_deref().unwrap().contains("scoped-token"));

        let job = load_job(&host).unwrap();
        assert_eq!(job.id, JOB);
        assert_eq!(job.origin, "https://fiesta.example/api/nori");
        assert_eq!(job.binding, binding("https://fiesta.example/api/nori", "scoped-token"));
        assert_eq!(job.state, Some(GenState::Queued));
        assert_eq!(host.status().as_deref(), Some("status_queued"));
        // The token is not in the saved job.
        assert_ne!(stored(&host, JOB_BINDING).as_deref(), Some("scoped-token"));
    }

    #[test]
    fn generate_refuses_a_second_create_while_the_job_is_pending() {
        let host = FakeHost::default().with_answers(vec![ok(202, format!(r#"{{"id":"{JOB}","state":"queued"}}"#))]);
        generate(&host);
        generate(&host);
        assert_eq!(host.sent.borrow().len(), 1);
        assert_eq!(host.notice().as_deref(), Some("job_pending"));
    }

    #[test]
    fn another_configuration_cannot_operate_the_saved_job() {
        let host = FakeHost::default().with_answers(vec![ok(202, format!(r#"{{"id":"{JOB}","state":"queued"}}"#))]);
        generate(&host);
        *host.config.borrow_mut() = Config { base: Some("https://fiesta.example/api/nori".into()), token: "other-token".into() };
        check(&host);
        assert_eq!(host.sent.borrow().len(), 1);
        assert_eq!(host.notice().as_deref(), Some("other_config"));

        show_saved_status(&host);
        assert_eq!(host.status().as_deref(), Some("status_other_config"));

        *host.config.borrow_mut() = Config { base: Some("https://other.example/api/nori".into()), token: "scoped-token".into() };
        cancel(&host);
        assert_eq!(host.sent.borrow().len(), 1);
        assert_eq!(host.notice().as_deref(), Some("other_config"));
    }

    #[test]
    fn check_reads_a_200_answer_and_updates_the_job() {
        let host = FakeHost::default().with_answers(vec![
            ok(202, format!(r#"{{"id":"{JOB}","state":"queued"}}"#)),
            ok(200, format!(r#"{{"id":"{JOB}","state":"running","phase":"music","progress":0.5}}"#)),
        ]);
        generate(&host);
        check(&host);
        let sent = host.sent.borrow();
        assert_eq!(sent[1].method, http::Method::Get);
        assert_eq!(sent[1].url, format!("https://fiesta.example/api/nori/generation/{JOB}"));
        assert_eq!(sent[1].body, None);
        let job = load_job(&host).unwrap();
        assert_eq!(job.state, Some(GenState::Running));
        assert_eq!(job.phase, "music");
        assert_eq!(job.progress, Some(50));
        assert_eq!(host.status().as_deref(), Some("status_running_phase"));
        assert_eq!(host.statuses.borrow().last().unwrap().1, vec!["music".to_string(), "50".to_string()]);
    }

    #[test]
    fn save_is_only_after_success_and_tracks_the_import() {
        let not_done = FakeHost::default().with_answers(vec![ok(202, format!(r#"{{"id":"{JOB}","state":"running"}}"#))]);
        generate(&not_done);
        save(&not_done);
        assert_eq!(not_done.sent.borrow().len(), 1);
        assert_eq!(not_done.notice().as_deref(), Some("generation_not_done"));

        let host = FakeHost::default().with_answers(vec![
            ok(202, format!(r#"{{"id":"{JOB}","state":"succeeded"}}"#)),
            ok(200, format!(r#"{{"id":"{IMPORT}","state":"indexing","detail":"x"}}"#)),
            ok(200, format!(r#"{{"id":"{IMPORT}","state":"ready"}}"#)),
        ]);
        generate(&host);
        save(&host);
        assert_eq!(host.sent.borrow()[1].method, http::Method::Post);
        assert_eq!(host.sent.borrow()[1].url, format!("https://fiesta.example/api/nori/generation/{JOB}/save"));
        assert_eq!(load_job(&host).unwrap().import_id.as_deref(), Some(IMPORT));
        assert_eq!(host.status().as_deref(), Some("status_importing"));

        // It is not in the library until the import says ready.
        assert!(!host.statuses.borrow().iter().any(|(words, _)| words == "status_in_library"));
        check_import(&host);
        assert_eq!(host.sent.borrow()[2].method, http::Method::Get);
        assert_eq!(host.sent.borrow()[2].url, format!("https://fiesta.example/api/nori/imports/{IMPORT}"));
        assert_eq!(load_job(&host).unwrap().import_state, Some(ImportState::Ready));
        assert_eq!(host.status().as_deref(), Some("status_in_library"));
    }

    #[test]
    fn a_job_without_an_import_cannot_be_checked_for_one() {
        let host = FakeHost::default().with_answers(vec![ok(202, format!(r#"{{"id":"{JOB}","state":"succeeded"}}"#))]);
        generate(&host);
        check_import(&host);
        assert_eq!(host.sent.borrow().len(), 1);
        assert_eq!(host.notice().as_deref(), Some("no_import"));
    }

    #[test]
    fn the_saved_job_status_is_shown_without_a_call() {
        let host = FakeHost::default().with_answers(vec![ok(202, format!(r#"{{"id":"{JOB}","state":"queued"}}"#))]);
        generate(&host);
        host.sent.borrow_mut().clear();
        show_saved_status(&host);
        assert!(host.sent.borrow().is_empty());
        assert_eq!(host.status().as_deref(), Some("status_queued"));
    }

    #[test]
    fn unknown_states_guids_and_oversized_answers_are_refused() {
        assert_eq!(parse_created(202, br#"{"id":"not-a-guid","state":"queued"}"#), Err(Failed::Invalid));
        assert_eq!(parse_created(202, format!(r#"{{"id":"{JOB}","state":"nonsense"}}"#).as_bytes()), Err(Failed::Invalid));
        assert_eq!(parse_created(200, format!(r#"{{"id":"{JOB}","state":"queued"}}"#).as_bytes()), Err(Failed::Http(200)));
        assert_eq!(parse_created(503, b"{}"), Err(Failed::Unavailable));
        assert_eq!(parse_import(200, format!(r#"{{"id":"{IMPORT}","state":"nonsense"}}"#).as_bytes()), Err(Failed::Invalid));
        assert_eq!(parse_import(200, br#"{"id":"2222","state":"ready"}"#), Err(Failed::Invalid));

        let big = format!(r#"{{"id":"{JOB}","state":"queued","pad":"{}"}}"#, "x".repeat(MAX_BODY));
        assert_eq!(parse_created(202, big.as_bytes()), Err(Failed::Invalid));

        let phase = "p".repeat(MAX_PHASE + 10);
        let (_, _, phase, progress) = parse_job(200, format!(r#"{{"id":"{JOB}","state":"running","phase":"{phase}","progress":250}}"#).as_bytes()).unwrap();
        assert_eq!(phase.chars().count(), MAX_PHASE);
        assert_eq!(progress, Some(100));
        let (_, _, _, progress) = parse_job(200, format!(r#"{{"id":"{JOB}","state":"running","phase":"x","progress":-4}}"#).as_bytes()).unwrap();
        assert_eq!(progress, Some(0));
        // An integer is already a percent; a float up to 1 is a fraction.
        let (_, _, _, progress) = parse_job(200, format!(r#"{{"id":"{JOB}","state":"running","phase":"x","progress":1}}"#).as_bytes()).unwrap();
        assert_eq!(progress, Some(1));
        let (_, _, _, progress) = parse_job(200, format!(r#"{{"id":"{JOB}","state":"running","phase":"x","progress":1.0}}"#).as_bytes()).unwrap();
        assert_eq!(progress, Some(100));
    }

    #[test]
    fn errors_never_log_the_body_or_token() {
        let host = FakeHost::default().with_answers(vec![
            ok(500, "private body marker".into()),
            ok(202, "secret marker".into()),
            ok(503, r#"{"error":"busy","reason":"private reason"}"#.into()),
        ]);
        generate(&host);
        generate(&host);
        generate(&host);
        let notices: Vec<String> = host.notices.borrow().iter().map(|(_, words, _)| words.clone()).collect();
        assert_eq!(notices, vec!["send_failed_status", "invalid_answer", "unavailable"]);
        for line in host.logs.borrow().iter() {
            assert!(!line.contains("scoped-token"));
            assert!(!line.contains("private body marker"));
            assert!(!line.contains("secret marker"));
            assert!(!line.contains("private reason"));
        }
    }

    #[test]
    fn a_missing_configuration_or_job_sends_nothing() {
        let host = FakeHost::default().with_config(Config { base: None, token: String::new() });
        generate(&host);
        check(&host);
        cancel(&host);
        save(&host);
        check_import(&host);
        assert!(host.sent.borrow().is_empty());
        assert!(host.statuses.borrow().iter().all(|(words, _)| words == "status_not_configured"));

        let host = FakeHost::default();
        check(&host);
        cancel(&host);
        save(&host);
        check_import(&host);
        assert!(host.sent.borrow().is_empty());
        assert!(host.notices.borrow().iter().all(|(_, words, _)| words == "no_job"));
    }

    #[test]
    fn an_invalid_seed_is_refused_before_any_request() {
        let host = FakeHost::default().with_request(Request { seed: None, ..request() });
        generate(&host);
        assert!(host.sent.borrow().is_empty());
        assert_eq!(host.notice().as_deref(), Some("invalid_seed"));
    }

    #[test]
    fn starting_and_interrupted_states_match_the_server() {
        let host = FakeHost::default().with_answers(vec![
            ok(202, format!(r#"{{"id":"{JOB}","state":"starting"}}"#)),
            ok(200, format!(r#"{{"id":"{JOB}","state":"interrupted","phase":"interrupted","progress":{{}}}}"#)),
        ]);
        generate(&host);
        assert!(load_job(&host).is_some());
        check(&host);
        assert_eq!(load_job(&host).unwrap().state, Some(GenState::Failed));
    }

    #[test]
    fn an_empty_progress_object_does_not_display_a_percentage() {
        let host = FakeHost::default().with_answers(vec![
            ok(202, format!(r#"{{"id":"{JOB}","state":"starting"}}"#)),
            ok(200, format!(r#"{{"id":"{JOB}","state":"running","phase":"sampling","progress":{{}}}}"#)),
        ]);
        generate(&host);
        check(&host);
        assert_eq!(load_job(&host).unwrap().progress, None);
        assert_eq!(host.status().as_deref(), Some("status_running_phase_unknown"));
    }

    #[test]
    fn cancellation_acknowledgment_waits_for_confirmed_status() {
        let host = FakeHost::default().with_answers(vec![
            ok(202, format!(r#"{{"id":"{JOB}","state":"running"}}"#)),
            ok(200, String::new()),
            ok(200, format!(r#"{{"id":"{JOB}","state":"cancelled","progress":{{}}}}"#)),
        ]);
        generate(&host);
        cancel(&host);
        assert_eq!(host.notice().as_deref(), Some("cancel_requested"));
        assert!(load_job(&host).unwrap().active());
        generate(&host);
        assert_eq!(host.sent.borrow().len(), 2);
        check(&host);
        assert_eq!(load_job(&host).unwrap().state, Some(GenState::Cancelled));
    }

    #[test]
    fn server_import_id_and_indexing_state_are_retained_until_ready() {
        let import = "22222222222242228222222222222222";
        let host = FakeHost::default().with_answers(vec![
            ok(202, format!(r#"{{"id":"{JOB}","state":"completed"}}"#)),
            ok(200, format!(r#"{{"id":"{import}","state":"indexing"}}"#)),
            ok(200, format!(r#"{{"id":"{import}","state":"ready","navidromeId":"nav-1"}}"#)),
        ]);
        generate(&host);
        save(&host);
        assert_eq!(load_job(&host).unwrap().import_id.as_deref(), Some(import));
        assert_eq!(host.status().as_deref(), Some("status_importing"));
        check_import(&host);
        assert_eq!(host.status().as_deref(), Some("status_in_library"));
        assert_eq!(host.sent.borrow()[2].url, format!("https://fiesta.example/api/nori/imports/{import}"));
        assert!(parse_import(200, format!(r#"{{"id":"{import}","state":"completed"}}"#).as_bytes()).is_err());
    }

    #[test]
    fn the_token_is_a_bearer_credential() {
        let headers = headers("scoped-token");
        assert_eq!(headers[0].name, "Content-Type");
        assert_eq!(headers[1].name, "Authorization");
        assert_eq!(headers[1].value, "Bearer scoped-token");
    }
}
