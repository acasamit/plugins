//! What the plugin's settings page picked: how finely the background draws
//! on every platform, and how often on a Mac, where the Metal background
//! has frames of its own.

use std::{
   sync::{
      PoisonError,
      RwLock,
   },
   time::Duration,
};

/// The shortest time between frames at the display's pace, 120 a second, in
/// case `nextDrawable` doesn't hold the render thread to it.
const DISPLAY: Duration = Duration::from_micros(8_333);

/// What the plugin's settings page picked last.
static SETTINGS: RwLock<Settings> = RwLock::new(Settings::DEFAULT);

/// How finely and how often the background draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
   /// The percent of the window's pixels each side to draw at, or None to
   /// draw at the theme's own resolution, which the Metal background lowers
   /// while the GPU is busy (`pacing.rs`).
   pub resolution: Option<u8>,
   /// The shortest time between frames while a Discord window has focus.
   /// Only the Metal background has frames of its own: on Windows and Linux
   /// it draws in GPUI's.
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
         settings.resolution = Some(percent);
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
pub fn picked() -> Settings {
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

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn reads_the_settings_page() {
      let settings = Settings::parse("75 30 10");
      assert_eq!(settings.resolution, Some(75));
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
      assert_eq!(picked().resolution, Some(50));
      assert!(set("auto 0 15"));
      assert_eq!(picked(), Settings::DEFAULT);
   }
}
