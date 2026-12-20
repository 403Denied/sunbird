use std::cell::RefCell;

use sunbird::plugin::{
   appearance::{
      Look,
      LookError,
      theme_css,
   },
   log::{
      Level,
      write,
   },
};

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "color",
      title = "Theme Color",
      description = "The chat's background, which the sidebar and menus take their shades from. A \
                     light color is darkened in Discord's dark mode, and a dark one lightened in \
                     its light mode.",
      default = "#313338",
      color
   )]
   color: String,
}

thread_local! {
   static SHOWN: RefCell<Option<Look>> = const { RefCell::new(None) };
}

/// Only Discord's backgrounds follow the color, and the rest keeps the shades
/// of its light or dark mode, so each mode gets one its text reads on.
fn css(color: &str) -> String {
   let rgb = u32::from_str_radix(color.trim_start_matches('#'), 16).unwrap_or_default();
   let [_, red, green, blue] = rgb.to_be_bytes().map(u32::from);
   let luma = (red * 299 + green * 587 + blue * 114) / 1000;
   let hex = |shade: &dyn Fn(u32) -> u32| {
      let [red, green, blue] = [red, green, blue].map(shade);
      format!("#{red:02x}{green:02x}{blue:02x}")
   };
   let dark = hex(&|channel| channel.saturating_sub(luma.saturating_sub(50)));
   let light = hex(&|channel| (channel + 215_u32.saturating_sub(luma)).min(255));
   // Discord's own code background is a veil of its blue.
   format!(
      ":root {{ --background-code: #00000026; }} .theme-dark {{ --background-secondary: {dark}; \
       }} .theme-light {{ --background-secondary: {light}; }}"
   )
}

fn show(color: &str) -> Result<(), String> {
   let look = theme_css(&css(color)).map_err(|err| {
      match err {
         LookError::Failed(why) => why,
         LookError::NotOnThisPlatform => "this Discord build can't be themed".to_owned(),
      }
   })?;
   SHOWN.set(Some(look));
   Ok(())
}

struct ClientTheme;

#[sunbird_sdk::plugin(
   platform: "desktop",
   settings: Options,
   grants: [],
   description: "Tints all of Discord with a color you pick",
   version: "0.1.0",
   min_sunbird: "2026.12.19.2012",
   author: "rainyyyz",
)]
impl Plugin for ClientTheme {
   async fn init() -> Result<(), String> {
      show(&Options::load().color)
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      if let Err(err) = show(&options.color) {
         write(Level::Warn, &format!("the old color stays: {err}"));
      }
   }
}
