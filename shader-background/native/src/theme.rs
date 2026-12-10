//! Follows the theme Sunbird applies, which it doesn't hand to native
//! libraries: about twice a second this reads `<home>/themes.json`
//! (`{"active": "<file>", "quick_css": "<css>"}`), and the active file in
//! `<home>/themes` again whenever its size or time changes. Quick CSS goes
//! over the file, as Sunbird applies it. A theme a plugin applies without
//! saving it (`phoenix.themes.setCss`) isn't seen.
//!
//! On Windows and Linux the resolution the settings page picks shrinks the
//! theme's `@resolution`. The Metal background shrinks its own drawable
//! instead.

use std::{
   fs,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      PoisonError,
      mpsc::{
         self,
         RecvTimeoutError,
         Sender,
      },
   },
   thread::JoinHandle,
   time::{
      Duration,
      SystemTime,
   },
};

use serde::Deserialize;

use crate::{
   background,
   css::{
      self,
      Theme,
   },
   settings,
};

const POLL: Duration = Duration::from_millis(500);
/// The largest theme file read; `@image` data URLs make some big.
const MAX_THEME_BYTES: u64 = 48 * 1024 * 1024;

/// `themes.json`, as Sunbird's `phoenix_themes::store::ThemeConfig` writes it.
#[derive(Default, Deserialize)]
struct Config {
   #[serde(default)]
   active:    Option<String>,
   #[serde(default)]
   quick_css: String,
}

/// The watcher thread, stopped by dropping its sender.
static WATCHER: Mutex<Option<(Sender<()>, JoinHandle<()>)>> = Mutex::new(None);

/// What the last look saw, so an unchanged theme isn't read again.
#[derive(PartialEq, Eq)]
struct Seen {
   config: Option<Vec<u8>>,
   file:   Option<(u64, SystemTime)>,
   share:  u8,
}

/// Starts following the theme in Sunbird's `home`.
pub fn start(home: PathBuf) {
   stop();
   let (tx, rx) = mpsc::channel::<()>();
   let spawned = std::thread::Builder::new()
      .name("sunbird-shader-theme".to_owned())
      .spawn(move || {
         let mut seen = None;
         loop {
            crate::guard((), || look(&home, &mut seen));
            match rx.recv_timeout(POLL) {
               Err(RecvTimeoutError::Timeout) => {},
               _ => return,
            }
         }
      });
   match spawned {
      Ok(handle) => *WATCHER.lock().unwrap_or_else(PoisonError::into_inner) = Some((tx, handle)),
      Err(err) => warn!("theme shader: starting the theme watcher: {err}"),
   }
}

/// Stops following the theme, once the watcher finished its look.
pub fn stop() {
   let watcher = WATCHER
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .take();
   if let Some((tx, handle)) = watcher {
      drop(tx);
      let _ = handle.join();
   }
}

/// The themes folder in `home`.
pub fn themes_dir(home: &Path) -> PathBuf {
   home.join("themes")
}

fn look(home: &Path, seen: &mut Option<Seen>) {
   let config_bytes = fs::read(home.join("themes.json")).ok();
   let config = config_bytes
      .as_deref()
      .and_then(|bytes| serde_json::from_slice::<Config>(bytes).ok())
      .unwrap_or_default();
   let dir = themes_dir(home);
   let file = config
      .active
      .as_deref()
      .filter(|file| valid_theme_file(file))
      .map(|file| dir.join(file));
   let stamp = file
      .as_deref()
      .and_then(|path| fs::metadata(path).ok())
      .and_then(|meta| Some((meta.len(), meta.modified().ok()?)));
   let share = share();
   let now = Seen {
      config: config_bytes,
      file: stamp,
      share,
   };
   if seen.as_ref() == Some(&now) {
      return;
   }
   *seen = Some(now);
   let theme = config
      .active
      .as_deref()
      .and_then(|file| {
         read_theme(&dir, file)
            .inspect_err(|err| warn!("theme shader: {err}"))
            .ok()
      })
      .unwrap_or_default();
   let theme = if config.quick_css.trim().is_empty() {
      theme
   } else {
      theme.merge(css::parse_css(&config.quick_css))
   };
   background::set(
      theme.shader.as_ref(),
      scaled(theme.resolution.unwrap_or(100), share),
      theme.image.as_deref(),
      theme.fallback(),
      theme.backdrop.unwrap_or_default(),
   );
}

/// The percent of the window's pixels each side the settings page lets the
/// background draw at, 100 on a Mac, where Metal shrinks its drawable.
fn share() -> u8 {
   if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
      100
   } else {
      settings::picked().resolution.unwrap_or(100)
   }
}

/// A theme's `@resolution`, `theme` percent of the window's size, shrunk to
/// `share` percent each side, at least 1.
fn scaled(theme: u8, share: u8) -> u8 {
   let percent = (u16::from(theme) * u16::from(share)).div_ceil(100);
   u8::try_from(percent).unwrap_or(u8::MAX).max(1)
}

/// Whether `file` is a plain `.theme.css` or `.theme.json` name, as Sunbird's
/// `valid_theme_file` checks.
fn valid_theme_file(file: &str) -> bool {
   let lower = file.to_ascii_lowercase();
   let stem = lower
      .strip_suffix(".theme.css")
      .or_else(|| lower.strip_suffix(".theme.json"));
   !(file.contains(['/', '\\', ':', '\0']) || file.starts_with('.') || file.contains(".."))
      && stem.is_some_and(|stem| !stem.is_empty())
}

/// Reads theme `file` in `dir`, refusing paths that lead out of it.
fn read_theme(dir: &Path, file: &str) -> Result<Theme, String> {
   if !valid_theme_file(file) {
      return Err(format!("invalid theme file {file}"));
   }
   let canonical_dir = fs::canonicalize(dir).map_err(|err| format!("reading themes: {err}"))?;
   let path = fs::canonicalize(dir.join(file)).map_err(|_| format!("no theme {file}"))?;
   let len = fs::metadata(&path).map_or(0, |meta| meta.len());
   if !path.starts_with(&canonical_dir) || !path.is_file() || len > MAX_THEME_BYTES {
      return Err(format!("no theme {file} to read"));
   }
   let text = fs::read_to_string(&path).map_err(|err| format!("reading {file}: {err}"))?;
   if file.to_ascii_lowercase().ends_with(".theme.json") {
      css::parse_json(&text)
   } else {
      Ok(css::parse_css(&text))
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn the_settings_shrink_the_themes_resolution() {
      assert_eq!(scaled(100, 100), 100);
      assert_eq!(scaled(100, 75), 75);
      assert_eq!(scaled(50, 50), 25);
      assert_eq!(scaled(1, 50), 1);
   }

   #[test]
   fn theme_files_stay_plain_names() {
      assert!(valid_theme_file("Glow.theme.css"));
      assert!(valid_theme_file("j.THEME.JSON"));
      for bad in [
         "../x.theme.css",
         "a/b.theme.css",
         "C:x.theme.css",
         ".theme.css",
         "x.css",
         ".hidden.theme.css",
      ] {
         assert!(!valid_theme_file(bad), "{bad}");
      }
   }
}
