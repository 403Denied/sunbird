use phoenix_runtime::Look;
use plugin_harness::{
   App,
   scenario,
};

fn css(app: &App) -> String {
   let looks = app.looks();
   let [Look::ThemeCss(css)] = &looks[..] else {
      panic!("one theme is on, not {looks:?}");
   };
   css.clone()
}

scenario!(tints_each_mode_with_a_shade_its_text_reads_on, |app| {
   app.setting("color").pick("#172019");
   assert!(css(app).contains(".theme-dark { --background-secondary: #172019; }"));
   assert!(css(app).contains(".theme-light { --background-secondary: #d2dbd4; }"));

   app.setting("color").pick("#cfe8d5");
   assert!(css(app).contains(".theme-dark { --background-secondary: #233c29; }"));
   assert!(css(app).contains(".theme-light { --background-secondary: #cfe8d5; }"));
});

scenario!(keeps_the_color_after_a_restart, |app| {
   app.setting("color").pick("#172019");
   let picked = css(app);

   app.restart();

   assert_eq!(css(app), picked);
});
