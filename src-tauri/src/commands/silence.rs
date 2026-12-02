//! Stops a recording nobody is listening to anymore: a "Still recording?"
//! prompt after 5 quiet minutes, an automatic stop after 10.
//!
//! The detector is deliberately adaptive. A fixed dBFS threshold is wrong:
//! across real recordings the mic's quiet floor ranged over ~38 dB (-78 to
//! -40 dBFS), and one mic-only recording never dropped below -40 dB, so a
//! threshold tuned in one room silently never fires in a noisier one. Each
//! source is instead compared against its own noise floor — the minimum
//! 1-second level over the last minute — and a second counts as active when
//! either source is [`ACTIVE_MARGIN_DB`] above it *and* louder than
//! [`MIN_ACTIVE_DB`] in absolute terms. Replayed over 37 real recordings
//! (1,014 minutes), no meeting produced even the 5-minute prompt, so the
//! 10-minute stop has better than 2x headroom.
//!
//! The absolute minimum is there because a margin alone over-reacts in a
//! very quiet room. One recording had a floor of -78 dBFS, which puts "10 dB
//! above it" at -68 — below ordinary room noise — so three inaudible blips a
//! minute (-57 dB, against speech around -30) kept resetting the clock and a
//! genuinely empty room never read as silent.
//!
//! [`SilenceDetector`] is pure (time is injected, nothing here sleeps or
//! touches Tauri) so those semantics are unit-testable. [`SilenceWatch`] is
//! the thin adapter the capture-watch tasks in `commands::recording` drive.
//!
//! Auto-stop does not tear the recording down itself. Like the tray, it asks
//! the frontend to stop (`RecordingSilenceAutoStop`), because stopping is a
//! frontend-owned sequence (AGENTS.md): the store, the navigation to the
//! conversation and the notes draft all live there.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Manager, State};
use tauri_specta::Event;
use tokio::sync::Notify;

use crate::capture::CaptureEvent;
use crate::db::service::StorageService;
use crate::error::AppError;
use crate::state::AppState;

pub(crate) const KEY_AUTO_STOP_ON_SILENCE: &str = "recording.auto_stop_on_silence";

/// Continuous quiet before the "Still recording?" prompt appears.
pub const PROMPT_AFTER: Duration = Duration::from_secs(5 * 60);
/// Continuous quiet before the recording is stopped for the user.
pub const AUTO_STOP_AFTER: Duration = Duration::from_secs(10 * 60);

/// Long enough to ride out a pause in conversation without the floor
/// creeping up to the speech level, short enough to follow a room that gets
/// noisier (a fan switching on) within a minute.
const FLOOR_WINDOW_SECS: usize = 60;
const ACTIVE_MARGIN_DB: f32 = 10.0;
/// Nothing quieter than this counts as a voice, whatever the floor is. Sits
/// between the loudest blips of an empty quiet room (about -55) and soft
/// speech (about -48); speech at the mic typically runs -45 to -25.
const MIN_ACTIVE_DB: f32 = -50.0;
/// What `rmsDb` reports for digital silence; also what an unusable reading
/// (NaN, infinity) is treated as so it can never poison a floor.
const DIGITAL_SILENCE_DB: f32 = -96.0;

/// What the caller should do after feeding the detector. Each transition is
/// reported once, not on every sample while the condition holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SilenceAction {
    None,
    Prompt,
    /// The prompt was showing and should go away (sound returned, paused,
    /// or the user answered).
    Cleared,
    AutoStop,
}

#[derive(Default)]
struct SourceTrack {
    /// Raw ~100ms samples of the second currently being collected.
    samples: Vec<f32>,
    /// One value per completed second, newest last, capped at the floor window.
    recent: VecDeque<f32>,
}

impl SourceTrack {
    fn push(&mut self, db: f32) {
        self.samples.push(if db.is_finite() {
            db
        } else {
            DIGITAL_SILENCE_DB
        });
    }

    /// Folds the finished second into the floor window and reports whether it
    /// rose [`ACTIVE_MARGIN_DB`] above the floor and past [`MIN_ACTIVE_DB`].
    /// The floor includes this second itself, so the very first second can
    /// never read as active.
    fn close_second(&mut self) -> bool {
        if self.samples.is_empty() {
            return false;
        }
        self.samples.sort_by(f32::total_cmp);
        let mid = self.samples.len() / 2;
        let level = if self.samples.len() % 2 == 1 {
            self.samples[mid]
        } else {
            (self.samples[mid - 1] + self.samples[mid]) / 2.0
        };
        self.samples.clear();
        if self.recent.len() == FLOOR_WINDOW_SECS {
            self.recent.pop_front();
        }
        self.recent.push_back(level);
        let floor = self.recent.iter().copied().fold(f32::INFINITY, f32::min);
        level > (floor + ACTIVE_MARGIN_DB).max(MIN_ACTIVE_DB)
    }
}

pub struct SilenceDetector {
    enabled: bool,
    mic: SourceTrack,
    system: SourceTrack,
    /// Whole-second index (of the injected clock) the open buckets belong to.
    current_second: Option<u64>,
    paused: bool,
    /// Start of the current run of inactive seconds.
    quiet_since: Option<Duration>,
    prompted: bool,
    auto_stopped: bool,
}

impl SilenceDetector {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            mic: SourceTrack::default(),
            system: SourceTrack::default(),
            current_second: None,
            paused: false,
            quiet_since: None,
            prompted: false,
            auto_stopped: false,
        }
    }

    /// Feeds one level sample. `now` is any monotonic offset (the caller
    /// passes time since the recording started); the detector never reads a
    /// clock itself.
    pub fn level(&mut self, now: Duration, mic_db: f32, system_db: f32) -> SilenceAction {
        // While paused the capture side discards frames, so the level it
        // keeps reporting is the last one measured, not what the room sounds
        // like. Counting it would read a pause as silence.
        if !self.enabled || self.paused {
            return SilenceAction::None;
        }
        let second = now.as_secs();
        let mut action = SilenceAction::None;
        if let Some(open) = self.current_second.filter(|&open| open != second) {
            action = self.close_second(open);
        }
        self.current_second = Some(second);
        self.mic.push(mic_db);
        self.system.push(system_db);
        action
    }

    /// Paused time is not silence, and the prompt (if up) is no longer
    /// relevant.
    pub fn pause(&mut self) -> SilenceAction {
        if !self.enabled {
            return SilenceAction::None;
        }
        self.paused = true;
        self.restart_clock()
    }

    /// Restarts the clock: the levels from before the pause say nothing about
    /// what happens next.
    pub fn resume(&mut self) {
        self.paused = false;
        self.restart_clock();
    }

    /// The user chose "Keep recording": quiet is counted afresh from here, so
    /// the prompt can return after another full 5 minutes.
    pub fn keep(&mut self) -> SilenceAction {
        if !self.enabled {
            return SilenceAction::None;
        }
        self.restart_clock()
    }

    fn restart_clock(&mut self) -> SilenceAction {
        self.mic.samples.clear();
        self.system.samples.clear();
        self.current_second = None;
        self.quiet_since = None;
        self.clear_episode()
    }

    fn clear_episode(&mut self) -> SilenceAction {
        let was_showing = self.prompted;
        self.prompted = false;
        self.auto_stopped = false;
        if was_showing {
            SilenceAction::Cleared
        } else {
            SilenceAction::None
        }
    }

    fn close_second(&mut self, second: u64) -> SilenceAction {
        // Both sources are always evaluated: short-circuiting would leave one
        // floor window a second behind.
        let mic_active = self.mic.close_second();
        let system_active = self.system.close_second();
        if mic_active || system_active {
            self.quiet_since = None;
            return self.clear_episode();
        }

        let start = Duration::from_secs(second);
        let since = *self.quiet_since.get_or_insert(start);
        let quiet = (start + Duration::from_secs(1)).saturating_sub(since);
        if quiet >= AUTO_STOP_AFTER && !self.auto_stopped {
            self.auto_stopped = true;
            // Set so a late burst of sound still reports `Cleared` for a
            // prompt that was never separately announced.
            self.prompted = true;
            SilenceAction::AutoStop
        } else if quiet >= PROMPT_AFTER && !self.prompted {
            self.prompted = true;
            SilenceAction::Prompt
        } else {
            SilenceAction::None
        }
    }
}

/// State shared between a session's capture-watch task and the commands the
/// prompt's buttons call.
#[derive(Default)]
pub struct SilenceControl {
    keep: Notify,
    prompt_visible: AtomicBool,
}

impl SilenceControl {
    /// Asks the watch task to restart its clock. A no-op unless the prompt
    /// is up: `Notify` stores a permit when nobody is waiting, and a stale
    /// one would later wipe out minutes of accumulated silence.
    pub(crate) fn request_keep(&self) {
        if self.prompt_visible.load(Ordering::SeqCst) {
            self.keep.notify_one();
        }
    }

    pub(crate) async fn kept(&self) {
        self.keep.notified().await;
    }
}

/// How an announced prompt ended; the only thing sent to analytics about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptOutcome {
    Kept,
    SoundReturned,
    Paused,
    Stopped,
}

impl PromptOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Kept => "kept",
            Self::SoundReturned => "sound_returned",
            Self::Paused => "paused",
            Self::Stopped => "stopped",
        }
    }
}

/// Reads the setting. Absent means on: this is a safety net people want
/// without having to find it first.
fn setting_enabled(stored: Option<serde_json::Value>) -> bool {
    stored.and_then(|v| v.as_bool()).unwrap_or(true)
}

pub(crate) async fn auto_stop_enabled(state: &AppState) -> bool {
    match state.storage.get_setting(KEY_AUTO_STOP_ON_SILENCE).await {
        Ok(stored) => setting_enabled(stored),
        Err(err) => {
            tracing::warn!(error = %err, "silence.setting_read_failed");
            true
        }
    }
}

/// Drives one session's detector from its capture events and turns the
/// detector's actions into events, the overlay and metrics.
pub(crate) struct SilenceWatch {
    app: AppHandle,
    conversation_id: String,
    control: Arc<SilenceControl>,
    detector: SilenceDetector,
    started: Instant,
}

impl SilenceWatch {
    pub(crate) fn new(
        app: AppHandle,
        conversation_id: String,
        control: Arc<SilenceControl>,
        enabled: bool,
    ) -> Self {
        Self {
            app,
            conversation_id,
            control,
            detector: SilenceDetector::new(enabled),
            started: Instant::now(),
        }
    }

    /// Pause and resume come from the capture stream itself rather than from
    /// the pause/resume commands, so they are ordered with the level samples
    /// they affect — no stale sample can slip in between the two.
    pub(crate) fn on_event(&mut self, event: &CaptureEvent) {
        match event {
            CaptureEvent::Level { mic_db, system_db } => {
                let action = self
                    .detector
                    .level(self.started.elapsed(), *mic_db, *system_db);
                self.apply(action, PromptOutcome::SoundReturned);
            }
            CaptureEvent::Paused => {
                let action = self.detector.pause();
                self.apply(action, PromptOutcome::Paused);
            }
            CaptureEvent::Resumed => self.detector.resume(),
            _ => {}
        }
    }

    /// The handle the watch task waits on for "Keep recording".
    pub(crate) fn control(&self) -> Arc<SilenceControl> {
        self.control.clone()
    }

    pub(crate) fn on_keep(&mut self) {
        let action = self.detector.keep();
        self.apply(action, PromptOutcome::Kept);
    }

    fn apply(&self, action: SilenceAction, cleared_by: PromptOutcome) {
        match action {
            SilenceAction::None => {}
            SilenceAction::Prompt => {
                self.control.prompt_visible.store(true, Ordering::SeqCst);
                let _ = crate::events::RecordingSilencePrompt {
                    conversation_id: self.conversation_id.clone(),
                }
                .emit(&self.app);
                #[cfg(target_os = "macos")]
                crate::commands::meeting_detection::show_silence_overlay(
                    &self.app,
                    &self.conversation_id,
                );
                self.app.state::<AppState>().metrics.track(
                    crate::metrics::events::SILENCE_PROMPT_SHOWN,
                    Default::default(),
                );
            }
            SilenceAction::Cleared => clear_prompt(
                &self.app,
                &self.control,
                &self.conversation_id,
                Some(cleared_by),
            ),
            SilenceAction::AutoStop => {
                clear_prompt(&self.app, &self.control, &self.conversation_id, None);
                self.app.state::<AppState>().metrics.track(
                    crate::metrics::events::SILENCE_AUTO_STOPPED,
                    Default::default(),
                );
                let _ = crate::events::RecordingSilenceAutoStop {
                    conversation_id: self.conversation_id.clone(),
                }
                .emit(&self.app);
            }
        }
    }
}

/// Takes the prompt down on every surface. Also called by the stop paths in
/// `commands::recording`, which abort the watch task and so can never reach
/// the detector's own `Cleared`. Does nothing when no prompt is up, so those
/// callers need no condition of their own.
pub(crate) fn clear_prompt(
    app: &AppHandle,
    control: &SilenceControl,
    conversation_id: &str,
    outcome: Option<PromptOutcome>,
) {
    if !control.prompt_visible.swap(false, Ordering::SeqCst) {
        return;
    }
    let _ = crate::events::RecordingSilenceCleared {
        conversation_id: conversation_id.to_string(),
    }
    .emit(app);
    crate::commands::meeting_detection::close_overlay(app);
    if let Some(outcome) = outcome {
        app.state::<AppState>().metrics.track(
            crate::metrics::events::SILENCE_PROMPT_RESOLVED,
            crate::metrics::properties::EventProperties::from([(
                "outcome",
                crate::metrics::properties::PropertyValue::Enum(outcome.as_str()),
            )]),
        );
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SilenceAutoStopSettings {
    pub enabled: bool,
}

#[tauri::command]
#[specta::specta]
pub async fn silence_auto_stop_get_settings(
    state: State<'_, AppState>,
) -> Result<SilenceAutoStopSettings, AppError> {
    Ok(SilenceAutoStopSettings {
        enabled: auto_stop_enabled(&state).await,
    })
}

/// Applies from the next recording: the detector is built when a recording
/// starts, and changing the rules under one already running would be the
/// surprising behavior.
#[tauri::command]
#[specta::specta]
pub async fn silence_auto_stop_set_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<(), AppError> {
    state
        .storage
        .set_setting(KEY_AUTO_STOP_ON_SILENCE, serde_json::Value::Bool(enabled))
        .await
}

/// "Keep recording", from the in-app modal or the overlay. Answered by the
/// watch task, which owns the detector; it then clears the prompt on both
/// surfaces. A click that arrives after the recording ended is not an error.
#[tauri::command]
#[specta::specta]
pub async fn silence_prompt_keep(
    state: State<'_, AppState>,
    conversation_id: String,
) -> Result<(), AppError> {
    if let Some(control) = state.recording.silence_control(&conversation_id) {
        control.request_keep();
    }
    Ok(())
}

/// "Stop and save" on the overlay. The overlay is a separate webview with no
/// access to the recording store, so this hands the stop to the main window
/// as an event (see `meeting_notification_start_recording` for the same
/// shape). No second confirmation: the overlay button was the confirmation.
#[tauri::command]
#[specta::specta]
pub async fn silence_prompt_stop(app: AppHandle, conversation_id: String) -> Result<(), AppError> {
    crate::commands::tray::show_main_window(&app);
    let _ = crate::events::RecordingSilenceStopRequested { conversation_id }.emit(&app);
    crate::commands::meeting_detection::close_overlay(&app);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: Duration = Duration::from_millis(100);

    /// Feeds a constant level for `secs` seconds at the real ~10 Hz rate,
    /// returning every non-`None` action with the time it fired.
    fn feed(
        d: &mut SilenceDetector,
        t: &mut Duration,
        secs: u64,
        mic: f32,
        sys: f32,
    ) -> Vec<(Duration, SilenceAction)> {
        let mut out = Vec::new();
        for _ in 0..secs * 10 {
            let action = d.level(*t, mic, sys);
            if action != SilenceAction::None {
                out.push((*t, action));
            }
            *t += STEP;
        }
        out
    }

    fn actions(fired: &[(Duration, SilenceAction)]) -> Vec<SilenceAction> {
        fired.iter().map(|(_, a)| *a).collect()
    }

    /// The case the absolute minimum exists for, taken from a real recording:
    /// an empty room with a -78 dB floor and a few -57 dB blips a minute. The
    /// blips are 21 dB over the floor but inaudible next to speech, and before
    /// the minimum they reset the clock every minute, so the room never read
    /// as silent.
    #[test]
    fn blips_in_a_very_quiet_room_do_not_count_as_a_voice() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        let mut fired = Vec::new();
        for _minute in 0..11 {
            fired.extend(feed(&mut d, &mut t, 55, -78.0, -96.0));
            fired.extend(feed(&mut d, &mut t, 3, -57.0, -96.0));
            fired.extend(feed(&mut d, &mut t, 2, -78.0, -96.0));
        }
        assert_eq!(
            actions(&fired),
            vec![SilenceAction::Prompt, SilenceAction::AutoStop],
            "inaudible blips must not hold the room 'active'"
        );
    }

    /// The other side of the same rule: a quiet room does not make real
    /// speech disappear. Soft speech at -45 is well past the minimum.
    #[test]
    fn soft_speech_in_a_very_quiet_room_still_counts() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        feed(&mut d, &mut t, 4 * 60, -78.0, -96.0);
        let fired = feed(&mut d, &mut t, 3, -45.0, -96.0);
        assert!(actions(&fired).is_empty());
        let fired = feed(&mut d, &mut t, 4 * 60, -78.0, -96.0);
        assert!(
            actions(&fired).is_empty(),
            "speech four minutes ago restarted the clock, so no prompt yet"
        );
    }

    #[test]
    fn prompt_fires_at_five_minutes_and_not_before() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        let fired = feed(&mut d, &mut t, 299, -60.0, -96.0);
        assert!(fired.is_empty(), "fired early: {fired:?}");
        let fired = feed(&mut d, &mut t, 2, -60.0, -96.0);
        assert_eq!(actions(&fired), vec![SilenceAction::Prompt]);
        assert_eq!(fired[0].0, PROMPT_AFTER);
    }

    #[test]
    fn auto_stop_fires_at_ten_minutes() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        let fired = feed(&mut d, &mut t, 700, -60.0, -96.0);
        assert_eq!(
            actions(&fired),
            vec![SilenceAction::Prompt, SilenceAction::AutoStop]
        );
        assert_eq!(fired[1].0, AUTO_STOP_AFTER);
    }

    #[test]
    fn each_action_fires_once_per_episode() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        let fired = feed(&mut d, &mut t, 1500, -60.0, -96.0);
        assert_eq!(
            actions(&fired),
            vec![SilenceAction::Prompt, SilenceAction::AutoStop]
        );
    }

    #[test]
    fn activity_resets_the_clock_and_clears_a_showing_prompt() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        feed(&mut d, &mut t, 310, -60.0, -96.0);
        // Speech, then silence long enough for the clock to matter again.
        let fired = feed(&mut d, &mut t, 3, -30.0, -96.0);
        assert_eq!(actions(&fired), vec![SilenceAction::Cleared]);
        let fired = feed(&mut d, &mut t, 290, -60.0, -96.0);
        assert!(fired.is_empty(), "clock was not reset: {fired:?}");
        let fired = feed(&mut d, &mut t, 20, -60.0, -96.0);
        assert_eq!(actions(&fired), vec![SilenceAction::Prompt]);
    }

    #[test]
    fn activity_before_the_prompt_emits_nothing() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        feed(&mut d, &mut t, 200, -60.0, -96.0);
        let fired = feed(&mut d, &mut t, 3, -30.0, -96.0);
        assert!(fired.is_empty());
    }

    #[test]
    fn paused_time_is_not_counted() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        feed(&mut d, &mut t, 200, -60.0, -96.0);
        assert_eq!(d.pause(), SilenceAction::None);
        // The sidecar keeps reporting the last level while paused.
        let fired = feed(&mut d, &mut t, 1000, -60.0, -96.0);
        assert!(fired.is_empty(), "paused time counted: {fired:?}");
    }

    #[test]
    fn resume_restarts_the_clock() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        feed(&mut d, &mut t, 250, -60.0, -96.0);
        d.pause();
        t += Duration::from_secs(1000);
        d.resume();
        let fired = feed(&mut d, &mut t, 290, -60.0, -96.0);
        assert!(fired.is_empty(), "resume kept the old clock: {fired:?}");
        let fired = feed(&mut d, &mut t, 20, -60.0, -96.0);
        assert_eq!(actions(&fired), vec![SilenceAction::Prompt]);
    }

    #[test]
    fn pausing_clears_a_showing_prompt() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        feed(&mut d, &mut t, 310, -60.0, -96.0);
        assert_eq!(d.pause(), SilenceAction::Cleared);
    }

    #[test]
    fn keep_restarts_the_clock_and_the_prompt_can_return() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        feed(&mut d, &mut t, 310, -60.0, -96.0);
        assert_eq!(d.keep(), SilenceAction::Cleared);
        let fired = feed(&mut d, &mut t, 290, -60.0, -96.0);
        assert!(
            fired.is_empty(),
            "keep did not restart the clock: {fired:?}"
        );
        let fired = feed(&mut d, &mut t, 320, -60.0, -96.0);
        assert_eq!(
            actions(&fired),
            vec![SilenceAction::Prompt, SilenceAction::AutoStop]
        );
    }

    #[test]
    fn keep_without_a_prompt_does_not_announce_anything() {
        let mut d = SilenceDetector::new(true);
        assert_eq!(d.keep(), SilenceAction::None);
    }

    #[test]
    fn a_noisy_room_still_hears_speech_and_ignores_a_steady_tone() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        // Floor settles at -40; the steady tone never rises above it.
        feed(&mut d, &mut t, 100, -40.0, -96.0);
        // 15 dB above the floor is speech, and keeps the clock from running.
        for _ in 0..10 {
            feed(&mut d, &mut t, 1, -25.0, -96.0);
            feed(&mut d, &mut t, 100, -40.0, -96.0);
        }
        // Without the speech the same room reads as silent.
        let fired = feed(&mut d, &mut t, 700, -40.0, -96.0);
        assert_eq!(
            actions(&fired),
            vec![SilenceAction::Prompt, SilenceAction::AutoStop]
        );
    }

    #[test]
    fn soft_speech_in_a_quiet_room_counts_as_active() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        feed(&mut d, &mut t, 100, -60.0, -96.0);
        // -48 is 12 dB above the -60 floor; speaking once a minute for ten
        // minutes must never reach the prompt.
        for _ in 0..10 {
            let fired = feed(&mut d, &mut t, 2, -48.0, -96.0);
            assert!(fired.is_empty());
            let fired = feed(&mut d, &mut t, 58, -60.0, -96.0);
            assert!(fired.is_empty());
        }
    }

    #[test]
    fn a_source_pinned_at_digital_silence_is_never_active() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        let fired = feed(&mut d, &mut t, 700, -96.0, -96.0);
        assert_eq!(
            actions(&fired),
            vec![SilenceAction::Prompt, SilenceAction::AutoStop]
        );
    }

    #[test]
    fn a_dead_mic_with_silent_system_audio_eventually_stops() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        let fired = feed(&mut d, &mut t, 700, -96.0, -75.0);
        assert!(actions(&fired).contains(&SilenceAction::AutoStop));
    }

    #[test]
    fn system_audio_alone_keeps_the_recording_alive() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        feed(&mut d, &mut t, 100, -80.0, -70.0);
        // A remote participant talks (mic silent) every few minutes.
        for _ in 0..6 {
            let fired = feed(&mut d, &mut t, 2, -80.0, -40.0);
            assert!(fired.is_empty());
            let fired = feed(&mut d, &mut t, 178, -80.0, -70.0);
            assert!(fired.is_empty());
        }
    }

    #[test]
    fn the_warmup_minute_never_prompts() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        // Loud start, then the room drops away while the floor is still the
        // minimum-so-far: nothing may fire inside the first minute, and the
        // drop itself must not read as activity.
        let mut fired = feed(&mut d, &mut t, 5, -30.0, -96.0);
        fired.extend(feed(&mut d, &mut t, 55, -70.0, -96.0));
        assert!(fired.is_empty());
        let fired = feed(&mut d, &mut t, 400, -70.0, -96.0);
        assert_eq!(actions(&fired), vec![SilenceAction::Prompt]);
    }

    #[test]
    fn a_disabled_detector_never_acts() {
        let mut d = SilenceDetector::new(false);
        let mut t = Duration::ZERO;
        let fired = feed(&mut d, &mut t, 1500, -96.0, -96.0);
        assert!(fired.is_empty());
        assert_eq!(d.pause(), SilenceAction::None);
        assert_eq!(d.keep(), SilenceAction::None);
    }

    #[test]
    fn unusable_readings_are_treated_as_silence() {
        let mut d = SilenceDetector::new(true);
        let mut t = Duration::ZERO;
        let fired = feed(&mut d, &mut t, 700, f32::NAN, f32::NEG_INFINITY);
        assert_eq!(
            actions(&fired),
            vec![SilenceAction::Prompt, SilenceAction::AutoStop]
        );
    }

    #[test]
    fn a_missing_setting_means_enabled() {
        assert!(setting_enabled(None));
        assert!(setting_enabled(Some(serde_json::Value::Bool(true))));
        assert!(!setting_enabled(Some(serde_json::Value::Bool(false))));
        // A malformed stored value falls back to the default rather than
        // silently disabling the safety net.
        assert!(setting_enabled(Some(serde_json::json!("off"))));
    }

    #[test]
    fn the_floor_is_the_minimum_over_the_last_minute() {
        let mut track = SourceTrack::default();
        for _ in 0..10 {
            track.push(-70.0);
        }
        assert!(!track.close_second());
        // Levels here sit above `MIN_ACTIVE_DB` on purpose: this test is about
        // the floor, and a sample at or below the absolute minimum is
        // inactive whatever the floor is (covered separately).
        for _ in 0..10 {
            track.push(-45.0);
        }
        // 25 dB above the -70 floor.
        assert!(track.close_second());
        // Once the quiet second leaves the window, -45 is the floor.
        for _ in 0..FLOOR_WINDOW_SECS {
            for _ in 0..10 {
                track.push(-45.0);
            }
            track.close_second();
        }
        for _ in 0..10 {
            track.push(-40.0);
        }
        // Only 5 dB over the new floor.
        assert!(!track.close_second());
    }

    /// The boundary the absolute minimum sets, at the unit level: a second
    /// far above its floor is still not a voice if it is below the minimum.
    #[test]
    fn a_second_below_the_absolute_minimum_is_never_active() {
        let mut track = SourceTrack::default();
        for _ in 0..10 {
            track.push(-90.0);
        }
        assert!(!track.close_second());
        for _ in 0..10 {
            track.push(-55.0);
        }
        // 35 dB over the floor, and still inaudible.
        assert!(!track.close_second());
        for _ in 0..10 {
            track.push(-40.0);
        }
        assert!(track.close_second());
    }
}
