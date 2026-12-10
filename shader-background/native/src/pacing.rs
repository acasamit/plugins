//! How finely the Metal background draws, from how long the GPU spends on
//! it. A Retina window has four pixels per point, which a heavy shader at
//! full size can keep a small GPU busy with all the time, and the shader
//! runs on its own thread even while Discord sits in the background. So
//! the background draws fewer pixels while the GPU spends more than half of
//! its time on it, down to one per point, and more again once it is calm.
//!
//! The plugin's settings page can fix the resolution instead, and picks how
//! often the background draws with and without focus ([`Settings`]).

use std::{
   sync::{
      PoisonError,
      RwLock,
   },
   time::{
      Duration,
      Instant,
   },
};

/// The shares of the window's pixels each side the background draws at,
/// finest first. Half a Retina window is one pixel per point, as on a
/// screen without Retina.
const LEVELS: [f64; 3] = [1.0, 0.75, 0.5];
/// How long the GPU's time is summed before it is judged.
const PERIOD: Duration = Duration::from_secs(1);
/// A share of the time on the GPU above this draws fewer pixels.
const BUSY: f64 = 0.5;
/// A share of the time below this, for [`CALM_PERIODS`] periods in a row,
/// draws more pixels again. Each level above costs about twice as much, so
/// this stays clear of [`BUSY`] once it went up.
const CALM: f64 = 0.2;
const CALM_PERIODS: u32 = 3;

/// The shortest time between frames at the display's pace, 120 a second, in
/// case `nextDrawable` doesn't hold the render thread to it.
const DISPLAY: Duration = Duration::from_micros(8_333);

/// What the plugin's settings page picked last.
static SETTINGS: RwLock<Settings> = RwLock::new(Settings::DEFAULT);

/// How finely and how often the background draws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
   /// The share of the window's pixels each side to draw at, or None to
   /// follow the GPU with a [`Scaler`].
   pub resolution: Option<f64>,
   /// The shortest time between frames while a Discord window has focus.
   pub focused:    Duration,
   /// The same while none has.
   pub unfocused:  Duration,
}

impl Settings {
   /// Following the GPU, at the display's pace with focus and 15 times a
   /// second without, as the settings page starts.
   const DEFAULT: Self = Self {
      resolution: None,
      focused:    DISPLAY,
      unfocused:  Duration::from_nanos(66_666_666),
   };

   /// Reads what `sunbird_shader_pacing` takes: the resolution, `auto` or a
   /// percent each side, then the frame rates with and without focus, 0 for
   /// the display's pace. Anything it can't read stays as by default.
   pub fn parse(text: &str) -> Self {
      let mut words = text.split_whitespace();
      let mut settings = Self::DEFAULT;
      if let Some(percent) = words.next().and_then(|word| word.parse::<u8>().ok())
         && (25..=100).contains(&percent)
      {
         settings.resolution = Some(f64::from(percent) / 100.0);
      }
      if let Some(rate) = words.next().and_then(rate) {
         settings.focused = rate;
      }
      if let Some(rate) = words.next().and_then(rate) {
         settings.unfocused = rate;
      }
      settings
   }
}

/// The time between frames at `word` frames a second, 0 for the display's
/// pace, never shorter than that.
fn rate(word: &str) -> Option<Duration> {
   match word.parse::<u32>().ok()? {
      0 => Some(DISPLAY),
      times @ 1..=240 => Some((Duration::from_secs(1) / times).max(DISPLAY)),
      _ => None,
   }
}

/// What the settings page picked last, or the defaults.
pub fn settings() -> Settings {
   *SETTINGS.read().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps what the settings page picked, from `text` as [`Settings::parse`]
/// reads it. Returns whether it changed.
pub fn set(text: &str) -> bool {
   let settings = Settings::parse(text);
   let mut kept = SETTINGS.write().unwrap_or_else(PoisonError::into_inner);
   let changed = *kept != settings;
   *kept = settings;
   changed
}

/// The level the background draws at, and the GPU time it took lately.
#[derive(Default)]
pub struct Scaler {
   level:   usize,
   /// Seconds the GPU spent since `started`.
   gpu:     f64,
   started: Option<Instant>,
   /// Periods in a row below [`CALM`].
   calm:    u32,
}

impl Scaler {
   /// The share of the window's pixels each side to draw at.
   pub const fn scale(&self) -> f64 {
      LEVELS[self.level]
   }

   /// Starts over at full size, for a shader whose cost isn't known yet.
   pub fn reset(&mut self) {
      *self = Self::default();
   }

   /// Counts `seconds` the GPU spent on one frame.
   pub fn add(&mut self, seconds: f64) {
      // Metal gives 0 for both times of a buffer that never ran.
      if seconds.is_finite() && seconds > 0.0 {
         self.gpu += seconds;
      }
   }

   /// Judges the time counted since the last period once one passed.
   /// Returns whether the scale changed.
   pub fn judge(&mut self, now: Instant) -> bool {
      let started = *self.started.get_or_insert(now);
      let elapsed = now.saturating_duration_since(started);
      if elapsed < PERIOD {
         return false;
      }
      let busy = self.gpu / elapsed.as_secs_f64();
      self.gpu = 0.0;
      self.started = Some(now);
      self.step(busy)
   }

   /// Moves a level for a period the GPU spent `busy` of on the background.
   fn step(&mut self, busy: f64) -> bool {
      if busy > BUSY {
         self.calm = 0;
         if self.level + 1 < LEVELS.len() {
            self.level += 1;
            return true;
         }
         return false;
      }
      if busy >= CALM || self.level == 0 {
         self.calm = 0;
         return false;
      }
      self.calm += 1;
      if self.calm < CALM_PERIODS {
         return false;
      }
      self.calm = 0;
      self.level -= 1;
      true
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   /// Runs one period with the GPU busy for `busy` of it.
   fn period(scaler: &mut Scaler, start: &mut Instant, busy: f64) -> bool {
      scaler.judge(*start);
      scaler.add(busy * PERIOD.as_secs_f64());
      *start += PERIOD;
      scaler.judge(*start)
   }

   #[test]
   fn a_busy_gpu_draws_fewer_pixels_down_to_half() {
      let mut scaler = Scaler::default();
      let mut now = Instant::now();
      assert!(period(&mut scaler, &mut now, 0.9));
      assert!((scaler.scale() - 0.75).abs() < f64::EPSILON);
      assert!(period(&mut scaler, &mut now, 0.9));
      assert!((scaler.scale() - 0.5).abs() < f64::EPSILON);
      assert!(!period(&mut scaler, &mut now, 0.9));
      assert!((scaler.scale() - 0.5).abs() < f64::EPSILON);
   }

   #[test]
   fn a_calm_gpu_draws_more_again_after_a_while() {
      let mut scaler = Scaler::default();
      let mut now = Instant::now();
      period(&mut scaler, &mut now, 0.9);
      assert!(!period(&mut scaler, &mut now, 0.1));
      assert!(!period(&mut scaler, &mut now, 0.1));
      assert!(period(&mut scaler, &mut now, 0.1));
      assert!((scaler.scale() - 1.0).abs() < f64::EPSILON);
   }

   #[test]
   fn in_between_stays_and_breaks_a_calm_run() {
      let mut scaler = Scaler::default();
      let mut now = Instant::now();
      period(&mut scaler, &mut now, 0.9);
      period(&mut scaler, &mut now, 0.1);
      period(&mut scaler, &mut now, 0.1);
      assert!(!period(&mut scaler, &mut now, 0.3));
      assert!(!period(&mut scaler, &mut now, 0.1));
      assert!((scaler.scale() - 0.75).abs() < f64::EPSILON);
   }

   #[test]
   fn judges_only_once_a_period_passed() {
      let mut scaler = Scaler::default();
      let now = Instant::now();
      scaler.judge(now);
      scaler.add(10.0);
      assert!(!scaler.judge(now + PERIOD / 2));
      assert!(scaler.judge(now + PERIOD));
   }

   #[test]
   fn a_new_shader_starts_at_full_size() {
      let mut scaler = Scaler::default();
      let mut now = Instant::now();
      period(&mut scaler, &mut now, 0.9);
      scaler.reset();
      assert!((scaler.scale() - 1.0).abs() < f64::EPSILON);
   }

   #[test]
   fn reads_the_settings_page() {
      let settings = Settings::parse("75 30 10");
      assert_eq!(settings.resolution, Some(0.75));
      assert_eq!(settings.focused, Duration::from_secs(1) / 30);
      assert_eq!(settings.unfocused, Duration::from_millis(100));
      let settings = Settings::parse("auto 0 5");
      assert_eq!(settings.resolution, None);
      assert_eq!(settings.focused, DISPLAY);
      assert_eq!(settings.unfocused, Duration::from_millis(200));
   }

   #[test]
   fn keeps_the_defaults_for_what_it_cant_read() {
      assert_eq!(Settings::parse(""), Settings::DEFAULT);
      assert_eq!(Settings::parse("10 1000 -3"), Settings::DEFAULT);
      assert_eq!(
         Settings::parse("fine 60").focused,
         Duration::from_secs(1) / 60
      );
      // Never faster than the display's pace.
      assert_eq!(Settings::parse("auto 240").focused, DISPLAY);
   }

   #[test]
   fn set_says_when_the_settings_changed() {
      assert!(set("50 60 15"));
      assert!(!set("50 60 15"));
      assert_eq!(settings().resolution, Some(0.5));
      assert!(set("auto 0 15"));
      assert_eq!(settings(), Settings::DEFAULT);
   }

   #[test]
   fn ignores_times_of_buffers_that_never_ran() {
      let mut scaler = Scaler::default();
      scaler.add(f64::NAN);
      scaler.add(-1.0);
      scaler.add(0.0);
      assert!(scaler.gpu.abs() < f64::EPSILON);
   }
}
