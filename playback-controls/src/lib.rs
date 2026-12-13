//! Playback controls: Normal and Nightcore presets, and your own speed and pitch, on the devices
//! sheet. A pair of speed and pitch is applied as one two-key override, so the plugin never leaves
//! playback at half a preset. The last pair you set by hand is kept in the plugin's rows, so switching
//! to Normal or Nightcore and back to Custom returns to it. The advanced page can also override
//! silence skipping and what Previous does. Everything here is a global playback change; turning the
//! plugin off removes the overrides.

use nori_plugin_sdk::slots::InfoLine;
use nori_plugin_sdk::types::{Song, Value};
use nori_plugin_sdk::{rows, settings, Category, Glyph, Lifecycle, Manifest, Place, Row, RowKind, Slots};

/// The narrowest and widest speed and pitch nori plays.
const MIN: f64 = 0.5;
const MAX: f64 = 2.0;

/// Keys in nori's settings that this plugin overrides.
const SPEED_KEY: &str = "playback.speed";
const PITCH_KEY: &str = "playback.pitch";
const SILENCE_KEY: &str = "silence.skip";
const PREVIOUS_KEY: &str = "queue.previousAlwaysSkips";

/// The row that chooses a preset, and the rows that hold its state.
const MODE: &str = "mode";
const SPEED: &str = "speed";
const PITCH: &str = "pitch";
const CUSTOM_SPEED: &str = "custom_speed";
const CUSTOM_PITCH: &str = "custom_pitch";

/// The advanced switches and the keys they override while on.
const ADVANCED: [(&str, &str); 2] = [("silence_skip", SILENCE_KEY), ("previous_always_skips", PREVIOUS_KEY)];

/// A speed and pitch pair.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pair {
    speed: f64,
    pitch: f64,
}

impl Pair {
    const NORMAL: Pair = Pair { speed: 1.0, pitch: 1.0 };
    const NIGHTCORE: Pair = Pair { speed: 1.25, pitch: 1.25 };

    fn new(speed: f64, pitch: f64) -> Pair {
        Pair { speed: level(speed), pitch: level(pitch) }
    }
}

/// A slider's value as nori shows it: inside the range, at the slider's two decimals.
fn level(v: f64) -> f64 {
    if v.is_finite() {
        (v.clamp(MIN, MAX) * 100.0).round() / 100.0
    } else {
        1.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Preset {
    Normal,
    Nightcore,
    Custom,
}

impl Preset {
    fn from_choice(choice: u32) -> Preset {
        match choice {
            1 => Preset::Nightcore,
            2 => Preset::Custom,
            _ => Preset::Normal,
        }
    }

    fn choice(self) -> u32 {
        match self {
            Preset::Normal => 0,
            Preset::Nightcore => 1,
            Preset::Custom => 2,
        }
    }

    /// What the preset plays, given the pair last set by hand.
    fn pair(self, custom: Pair) -> Pair {
        match self {
            Preset::Normal => Pair::NORMAL,
            Preset::Nightcore => Pair::NIGHTCORE,
            Preset::Custom => custom,
        }
    }
}

/// What the rows say now.
#[derive(Clone, Copy, Debug, PartialEq)]
struct State {
    preset: Preset,
    /// The pair the two sliders show.
    shown: Pair,
    /// The pair kept for Custom.
    custom: Pair,
}

/// What one changed row does, decided without touching nori.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Move {
    state: State,
    /// The pair to apply as one override; none when the change only edits the saved pair.
    apply: Option<Pair>,
    /// The values to show in the two sliders, if they change.
    show_sliders: Option<Pair>,
    /// The preset to show, if it changes (a slider change enters Custom).
    show_preset: Option<Preset>,
    /// Whether the pair is a new custom pair to save.
    save_custom: bool,
}

fn level_of(value: Option<Value>) -> Option<f64> {
    match value {
        Some(Value::Level(v)) => Some(level(v)),
        _ => None,
    }
}

fn state_from_rows() -> State {
    let preset = match rows::get(MODE) {
        Some(Value::Choice(i)) => Preset::from_choice(i),
        _ => Preset::Normal,
    };
    let custom = Pair::new(level_of(rows::get(CUSTOM_SPEED)).unwrap_or(1.0), level_of(rows::get(CUSTOM_PITCH)).unwrap_or(1.0));
    // Custom's rows are its source of truth: the sliders may still show the preset last picked.
    let shown = preset.pair(custom);
    State { preset, shown, custom }
}

/// The next state for a row's change; None for a row this plugin doesn't handle.
fn moved(row: &str, value: &Value, now: State) -> Option<Move> {
    match (row, value) {
        (MODE, Value::Choice(choice)) => {
            let preset = Preset::from_choice(*choice);
            let pair = preset.pair(now.custom);
            Some(Move {
                state: State { preset, shown: pair, custom: now.custom },
                apply: Some(pair),
                show_sliders: Some(pair),
                show_preset: None,
                save_custom: false,
            })
        }
        (SPEED, Value::Level(speed)) => {
            let pair = Pair::new(*speed, now.shown.pitch);
            Some(Move {
                state: State { preset: Preset::Custom, shown: pair, custom: pair },
                apply: Some(pair),
                show_sliders: Some(pair),
                show_preset: Some(Preset::Custom),
                save_custom: true,
            })
        }
        (PITCH, Value::Level(pitch)) => {
            let pair = Pair::new(now.shown.speed, *pitch);
            Some(Move {
                state: State { preset: Preset::Custom, shown: pair, custom: pair },
                apply: Some(pair),
                show_sliders: Some(pair),
                show_preset: Some(Preset::Custom),
                save_custom: true,
            })
        }
        (CUSTOM_SPEED, Value::Level(speed)) => edited_custom(Pair::new(*speed, now.custom.pitch), now),
        (CUSTOM_PITCH, Value::Level(pitch)) => edited_custom(Pair::new(now.custom.speed, *pitch), now),
        _ => None,
    }
}

/// Editing the saved pair changes playback only while Custom is picked.
fn edited_custom(custom: Pair, now: State) -> Option<Move> {
    let in_custom = now.preset == Preset::Custom;
    Some(Move {
        state: State { preset: now.preset, shown: if in_custom { custom } else { now.shown }, custom },
        apply: in_custom.then_some(custom),
        show_sliders: in_custom.then_some(custom),
        show_preset: None,
        save_custom: false,
    })
}

fn apply_pair(pair: Pair) {
    let _ = settings::override_(&[(SPEED_KEY.to_string(), Value::Level(pair.speed)), (PITCH_KEY.to_string(), Value::Level(pair.pitch))]);
}

fn apply_switch(key: &str, on: bool) {
    if on {
        let _ = settings::override_(&[(key.to_string(), Value::Switch(true))]);
    } else {
        settings::clear(&[key.to_string()]);
    }
}

fn show(pair: Pair) {
    rows::set(&[(SPEED.to_string(), Value::Level(pair.speed)), (PITCH.to_string(), Value::Level(pair.pitch))]);
}

fn show_custom(pair: Pair) {
    rows::set(&[(CUSTOM_SPEED.to_string(), Value::Level(pair.speed)), (CUSTOM_PITCH.to_string(), Value::Level(pair.pitch))]);
}

/// A song's Details line: what playback is set to at this moment.
fn info_lines(speed: f64, pitch: f64) -> Vec<InfoLine> {
    vec![InfoLine { words: format!("Speed {:.2}× · Pitch {:.2}×", level(speed), level(pitch)), link: None }]
}

fn effective_level(key: &str) -> f64 {
    match settings::effective(key) {
        Some(Value::Level(v)) => level(v),
        _ => 1.0,
    }
}

#[derive(Default)]
struct PlaybackControls;

impl Lifecycle for PlaybackControls {
    fn start(&mut self) {
        let state = state_from_rows();
        show(state.shown);
        show_custom(state.custom);
        apply_pair(state.shown);
        for (row, key) in ADVANCED {
            apply_switch(key, matches!(rows::get(row), Some(Value::Switch(true))));
        }
    }

    fn changed(&mut self, row: String, value: Value) {
        if let Some((_, key)) = ADVANCED.iter().find(|(r, _)| *r == row) {
            if let Value::Switch(on) = value {
                apply_switch(key, on);
            }
            return;
        }
        let Some(change) = moved(&row, &value, state_from_rows()) else { return };
        if let Some(preset) = change.show_preset {
            rows::set(&[(MODE.to_string(), Value::Choice(preset.choice()))]);
        }
        if let Some(pair) = change.show_sliders {
            show(pair);
        }
        if change.save_custom {
            show_custom(change.state.custom);
        }
        if let Some(pair) = change.apply {
            apply_pair(pair);
        }
    }
}

impl Slots for PlaybackControls {
    fn song_info(&mut self, _song: Song) -> Vec<InfoLine> {
        info_lines(effective_level(SPEED_KEY), effective_level(PITCH_KEY))
    }
}

const ROWS: &[Row] = &[
    Row::new("note", RowKind::Note),
    Row::segments(MODE, &["normal", "nightcore", "custom"], 0).glyph(Glyph::Gauge),
    Row::level(SPEED, MIN, MAX, 0.01, 1.0).unit("times").hint("speed_hint"),
    Row::level(PITCH, MIN, MAX, 0.01, 1.0).unit("times").hint("pitch_hint"),
    Row::page("advanced").hint("advanced_hint").glyph(Glyph::Tune),
    Row::new("saved", RowKind::Section).on("advanced"),
    Row::level(CUSTOM_SPEED, MIN, MAX, 0.01, 1.0).unit("times").on("advanced"),
    Row::level(CUSTOM_PITCH, MIN, MAX, 0.01, 1.0).unit("times").on("advanced"),
    Row::new("overrides", RowKind::Section).on("advanced"),
    Row::switch("silence_skip", false).hint("leave_hint").on("advanced"),
    Row::switch("previous_always_skips", false).hint("leave_hint").on("advanced"),
    Row::new("advanced_note", RowKind::Note).on("advanced"),
];

const MANIFEST: Manifest = Manifest {
    overrides: &[SPEED_KEY, PITCH_KEY, SILENCE_KEY, PREVIOUS_KEY],
    rows: ROWS,
    places: &[Place::Devices, Place::SongInfo],
    category: Category::Playback,
    ..Manifest::new("fm.nori.personal.playback-controls")
};

nori_plugin_sdk::plugin!(PlaybackControls, MANIFEST, lifecycle, slots);

#[cfg(test)]
mod tests {
    use super::*;

    fn state(preset: Preset, shown: Pair, custom: Pair) -> State {
        State { preset, shown, custom }
    }

    #[test]
    fn normal_and_nightcore_are_whole_pairs() {
        assert_eq!(Pair::NORMAL, Pair { speed: 1.0, pitch: 1.0 });
        assert_eq!(Pair::NIGHTCORE, Pair { speed: 1.25, pitch: 1.25 });
        assert_eq!(Preset::Normal.pair(Pair::new(0.8, 1.1)), Pair::NORMAL);
        assert_eq!(Preset::Nightcore.pair(Pair::new(0.8, 1.1)), Pair::NIGHTCORE);
    }

    #[test]
    fn sliders_enter_custom_with_the_other_value_kept() {
        let before = state(Preset::Normal, Pair::NORMAL, Pair::new(0.8, 1.1));
        let change = moved(SPEED, &Value::Level(1.12), before).unwrap();
        assert_eq!(change.state.preset, Preset::Custom);
        assert_eq!(change.apply, Some(Pair::new(1.12, 1.0)));
        assert_eq!(change.state.custom, Pair::new(1.12, 1.0));
        assert_eq!(change.show_preset, Some(Preset::Custom));
        assert!(change.save_custom);

        let change = moved(PITCH, &Value::Level(0.9), state(Preset::Nightcore, Pair::NIGHTCORE, Pair::new(0.8, 1.1))).unwrap();
        assert_eq!(change.apply, Some(Pair::new(1.25, 0.9)));
    }

    #[test]
    fn leaving_and_returning_to_custom_keeps_the_saved_pair() {
        let custom = Pair::new(0.84, 1.16);
        let normal = moved(MODE, &Value::Choice(0), state(Preset::Custom, custom, custom)).unwrap();
        assert_eq!(normal.apply, Some(Pair::NORMAL));
        assert_eq!(normal.state.custom, custom);

        let custom_again = moved(MODE, &Value::Choice(2), state(Preset::Normal, Pair::NORMAL, custom)).unwrap();
        assert_eq!(custom_again.apply, Some(custom));
        assert_eq!(custom_again.show_sliders, Some(custom));
        assert_eq!(custom_again.state.shown, custom);
    }

    #[test]
    fn saved_pair_edits_apply_only_in_custom() {
        let outside = moved(CUSTOM_SPEED, &Value::Level(0.75), state(Preset::Normal, Pair::NORMAL, Pair::new(0.8, 1.1))).unwrap();
        assert_eq!(outside.apply, None);
        assert_eq!(outside.state.custom, Pair::new(0.75, 1.1));

        let inside = moved(CUSTOM_PITCH, &Value::Level(0.95), state(Preset::Custom, Pair::new(0.8, 1.1), Pair::new(0.8, 1.1))).unwrap();
        assert_eq!(inside.apply, Some(Pair::new(0.8, 0.95)));
        assert_eq!(inside.show_sliders, Some(Pair::new(0.8, 0.95)));
    }

    #[test]
    fn values_stay_on_the_slider() {
        assert_eq!(level(0.1), 0.5);
        assert_eq!(level(9.0), 2.0);
        assert_eq!(level(f64::NAN), 1.0);
        assert_eq!(level(1.234), 1.23);
    }

    #[test]
    fn details_lines_are_a_two_decimal_snapshot() {
        let lines = info_lines(1.25, 0.8);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].words, "Speed 1.25× · Pitch 0.80×");
        assert_eq!(lines[0].link, None);
    }

    #[test]
    fn only_whole_pair_rows_move() {
        assert!(moved("unknown", &Value::Level(1.0), state(Preset::Normal, Pair::NORMAL, Pair::NORMAL)).is_none());
        assert!(moved(SPEED, &Value::Switch(true), state(Preset::Normal, Pair::NORMAL, Pair::NORMAL)).is_none());
    }

    #[test]
    fn choice_maps_to_a_known_preset() {
        assert_eq!(Preset::from_choice(0), Preset::Normal);
        assert_eq!(Preset::from_choice(1), Preset::Nightcore);
        assert_eq!(Preset::from_choice(2), Preset::Custom);
        assert_eq!(Preset::from_choice(99), Preset::Normal);
    }
}
