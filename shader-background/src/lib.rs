//! Draws a theme's `@shader background { ... }` behind Discord's window.
//!
//! The drawing runs in a native library (`native/`) inside Discord's process,
//! which reads the active theme itself. This half loads it and hands it the
//! gateway events shaders react to, and how finely the settings page says
//! to draw, and how often on a Mac.

use std::cell::RefCell;

use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::running_on,
   log::{
      Level,
      write,
   },
   native,
   settings::Value as SettingValue,
   types::Platform,
};
use sunbird_sdk::Event;

/// The library for each platform, pinned by hash. Set when building, so a
/// release and the libraries it was built with always match.
const WINDOWS: Option<(&str, &str)> = pinned(
   option_env!("SHADER_BACKGROUND_NATIVE_WINDOWS_X86_64_URL"),
   option_env!("SHADER_BACKGROUND_NATIVE_WINDOWS_X86_64_SHA256"),
);
const LINUX: Option<(&str, &str)> = pinned(
   option_env!("SHADER_BACKGROUND_NATIVE_LINUX_X86_64_URL"),
   option_env!("SHADER_BACKGROUND_NATIVE_LINUX_X86_64_SHA256"),
);
const MACOS: Option<(&str, &str)> = pinned(
   option_env!("SHADER_BACKGROUND_NATIVE_MACOS_ARM64_URL"),
   option_env!("SHADER_BACKGROUND_NATIVE_MACOS_ARM64_SHA256"),
);

const fn pinned(url: Option<&'static str>, sha256: Option<&'static str>) -> Option<(&'static str, &'static str)> {
   match (url, sha256) {
      (Some(url), Some(sha256)) => Some((url, sha256)),
      _ => None,
   }
}

/// How many pixels the background draws on Windows and Linux.
#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum Resolution {
   #[choice(value = "100", label = "Full")]
   Full,
   #[choice(value = "75", label = "Three quarters")]
   ThreeQuarters,
   #[choice(value = "50", label = "Half")]
   Half,
}

/// How many pixels the Metal background draws, which it can lower on its
/// own.
#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum MacResolution {
   #[choice(value = "auto", label = "Auto, lower while the GPU is busy")]
   Auto,
   #[choice(value = "100", label = "Full")]
   Full,
   #[choice(value = "75", label = "Three quarters")]
   ThreeQuarters,
   #[choice(value = "50", label = "Half")]
   Half,
}

/// How often the background draws while Discord has focus, 0 for as often
/// as the display shows a frame.
#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum Rate {
   #[choice(value = "0", label = "As often as the display")]
   Display,
   #[choice(value = "60", label = "60 a second")]
   Sixty,
   #[choice(value = "30", label = "30 a second")]
   Thirty,
}

/// How often the background draws while Discord doesn't have focus.
#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum BackgroundRate {
   #[choice(value = "30", label = "30 a second")]
   Thirty,
   #[choice(value = "15", label = "15 a second")]
   Fifteen,
   #[choice(value = "10", label = "10 a second")]
   Ten,
   #[choice(value = "5", label = "5 a second")]
   Five,
}

/// The settings page on Windows and Linux, where the background draws in
/// GPUI's frames and so at their rate.
#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "resolution",
      title = "Resolution",
      description = "How many pixels the background draws. Fewer is lighter on the GPU",
      default = Resolution::Full
   )]
   resolution: Resolution,
}

/// The settings page on a Mac, where the background has frames of its own.
#[derive(sunbird_sdk::Settings)]
struct MacOptions {
   #[setting(
      key = "resolution",
      title = "Resolution",
      description = "How many pixels the background draws. Fewer is lighter on the GPU",
      default = MacResolution::Auto
   )]
   resolution:      MacResolution,
   #[setting(
      key = "rate",
      title = "Frame rate",
      description = "How often the background moves while Discord has focus",
      default = Rate::Display
   )]
   rate:            Rate,
   #[setting(
      key = "background_rate",
      title = "Frame rate in the background",
      description = "How often it moves while another app has focus",
      default = BackgroundRate::Fifteen
   )]
   background_rate: BackgroundRate,
}

impl MacOptions {
   /// What `sunbird_shader_pacing` takes: the resolution, then the two
   /// rates.
   fn pacing(&self) -> String {
      format!(
         "{} {} {}",
         self.resolution.as_str(),
         self.rate.as_str(),
         self.background_rate.as_str()
      )
   }
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Ready,
   MessageCreate,
   TypingStart,
   VoiceStateUpdate,
}

impl Hook {
   const fn event(self) -> Event {
      match self {
         Self::Ready => Event::Ready,
         Self::MessageCreate => Event::MessageCreate,
         Self::TypingStart => Event::TypingStart,
         Self::VoiceStateUpdate => Event::VoiceStateUpdate,
      }
   }
}

#[derive(Default)]
struct State {
   library:       Option<u32>,
   subscriptions: Vec<Subscription>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::default();
}

struct ShaderBackground;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [gateway, native],
   description: "Draws a theme's @shader background behind Discord's window",
   version: "0.1.0",
   author: "acasamit, mantikafasi",
   platform: ["windows-x86_64", "linux-x86_64", "macos-arm64"],
   min_sunbird: "2026.12.06.2239",
   warning: "Downloads and runs native code inside Discord to draw background shaders",
)]
impl Plugin for ShaderBackground {
   async fn init() -> Result<(), String> {
      let platform = running_on();
      let (url, sha256) = match platform {
         Platform::Windows => WINDOWS,
         Platform::Linux => LINUX,
         Platform::Macos => MACOS,
         _ => None,
      }
      .ok_or("no native library for this platform in this build")?;
      let library = native::load(url.to_owned(), sha256.to_owned()).await?;
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let mut subscriptions = Vec::new();
      for hook in [Hook::Ready, Hook::MessageCreate, Hook::TypingStart, Hook::VoiceStateUpdate] {
         match subscribe(hook.into(), hook.event().name(), all) {
            Ok(subscription) => subscriptions.push(subscription),
            Err(err) => write(Level::Warn, &format!("{}: {err:?}", hook.event().name())),
         }
      }
      STATE.with_borrow_mut(|state| {
         state.library = Some(library);
         state.subscriptions = subscriptions;
      });
      if matches!(platform, Platform::Macos) {
         MacOptions::define();
      } else {
         Options::define();
      }
      send_pacing(library);
      Ok(())
   }

   async fn setting_changed(_key: String, _value: SettingValue) {
      if let Some(library) = STATE.with_borrow(|state| state.library) {
         send_pacing(library);
      }
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let Some(library) = STATE.with_borrow(|state| state.library) else {
         return;
      };
      // The event's name, a newline, then its JSON.
      let mut arg = tag.event().name().as_bytes().to_vec();
      arg.push(b'\n');
      arg.extend_from_slice(payload.json().to_text().as_bytes());
      if let Err(err) = native::call(library, "sunbird_shader_event", &arg) {
         write(Level::Warn, &format!("forwarding an event: {err}"));
      }
   }
}

/// Tells the library how finely to draw, and how often on a Mac.
fn send_pacing(library: u32) {
   let pacing = if matches!(running_on(), Platform::Macos) {
      MacOptions::load().pacing()
   } else {
      Options::load().resolution.as_str().to_owned()
   };
   if let Err(err) = native::call(library, "sunbird_shader_pacing", pacing.as_bytes()) {
      write(
         Level::Warn,
         &format!("sending the frame rate and resolution: {err}"),
      );
   }
}
