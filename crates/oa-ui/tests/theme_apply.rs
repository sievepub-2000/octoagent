//! Picking a theme recolours the panel (2026-10-18: the theme menu changed nothing). Runs the real
//! `AppWindow` on Slint's headless testing backend, so it needs no screen.

use oa_ui::theme::{ApplyOptions, apply, color};
use slint::ComponentHandle;

#[test]
fn applying_a_light_theme_after_a_dark_one_recolours_the_theme_global() {
    i_slint_backend_testing::init_no_event_loop();
    let app = oa_ui::AppWindow::new().expect("panel window");
    let themes = oa_theme::ThemeRegistry::new(std::env::temp_dir().join("oa-ui-theme-apply-test"));
    let opts = ApplyOptions::default();

    let dark = themes.resolve("glass-dark", 0, false).expect("glass-dark");
    apply(&app, &dark, &opts);
    let g = app.global::<oa_ui::Theme>();
    assert_eq!(g.get_id(), "glass-dark");
    assert!(g.get_dark());
    let dark_surface = g.get_surface_glass();
    let dark_card = g.get_surface_card();
    let dark_text = g.get_text_primary();
    assert_eq!(dark_text, color(dark.text_primary));

    let light = themes.resolve("glass-light", 0, false).expect("glass-light");
    apply(&app, &light, &opts);
    assert_eq!(g.get_id(), "glass-light");
    assert!(!g.get_dark());
    assert_eq!(g.get_surface_glass(), color(light.surface_glass));
    assert_eq!(g.get_surface_card(), color(light.surface_card));
    assert_eq!(g.get_text_primary(), color(light.text_primary));
    assert_ne!(
        g.get_surface_glass(),
        dark_surface,
        "the panel background changes"
    );
    assert_ne!(g.get_surface_card(), dark_card);
    assert_ne!(g.get_text_primary(), dark_text, "the text colour changes");

    let solid = themes.resolve("solid-light", 0, false).expect("solid-light");
    apply(&app, &solid, &opts);
    assert_eq!(g.get_surface_glass(), color(solid.surface_glass));
    assert!(!g.get_is_glass());
}
