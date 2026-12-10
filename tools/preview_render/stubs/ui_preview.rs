/// Host-only: renders one static frame of `design` with sample values.
pub fn render_preview(design: u8) -> Vec<u16> {
    let mut cfg = DashConfig::default();
    cfg.display_design = design;
    // RPM_GRADIENT=1 renders with the RPM colour gradient switched on
    cfg.rpm_gradient = std::env::var("RPM_GRADIENT").is_ok();
    cfg.bg_style = std::env::var("BG_STYLE").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    // PRIMARY=RRGGBB overrides the accent colour (e.g. the blue app thumbnails)
    if let Ok(h) = std::env::var("PRIMARY") {
        if let Ok(v) = u32::from_str_radix(h.trim_start_matches('#'), 16) {
            cfg.primary_color_rgb565 = crate::state::rgb888_to_565((v >> 16) as u8, (v >> 8) as u8, v as u8);
        }
    }
    // BGCOL=RRGGBB overrides the background colour
    if let Ok(h) = std::env::var("BGCOL") {
        if let Ok(v) = u32::from_str_radix(h.trim_start_matches('#'), 16) {
            cfg.bg_color_rgb565 = crate::state::rgb888_to_565((v >> 16) as u8, (v >> 8) as u8, v as u8);
        }
    }
    let mut fonts = DashFonts::load();
    let theme = Theme::from_cfg(&cfg);
    fonts.rebuild_caches(&cfg, &theme);
    let slots = resolve_slots(&cfg);
    let mut fb = vec![0u16; LCD_WIDTH * LCD_HEIGHT];
    let mut st = FbState::default();
    st.valid = true;
    st.config_gen = 1;
    st.display_design = design;
    fonts.build_backdrop(&theme, design, (1, design));
    fonts.bg.blit_all(&mut fb);
    // Sample values per slot (EGT, CLT, oil P, AFR, boost, VBAT by default)
    let mut vals = [0i32; 6];
    for (i, s) in slots.iter().enumerate() {
        let id = cfg.params.get(s.param_idx).map(|p| p.id.clone()).unwrap_or_default();
        let v: f32 = match id.as_str() {
            "egt" => 742.0, "coolant" => 88.0, "oil_press" => 380.0, "afr" => 14.2,
            "boost" => 95.0, "vbat" => 13.9, "oil_temp" => 92.0, "fuel_level" => 75.0, _ => 50.0,
        };
        vals[i] = match s.decimals { 1 => (v * 10.0) as i32, 2 => (v * 100.0) as i32, _ => v as i32 };
    }
    let frame = Frame {
        cfg: &cfg, slots: &slots, vals: &vals,
        smooth_rpm: std::env::var("RPM").ok().and_then(|v| v.parse().ok()).unwrap_or(4850.0), smooth_speed: 128.0, disp_rpm: 4850, disp_speed: 128, peak_speed: 128,
        gear: 3, egt_alarm: false, shift_active: false, shift_flash: false,
        odometer_km: 165274.0, trip_km: 42.7,
    };
    // BG_ONLY=1 renders just the backdrop (texture picker thumbnails)
    if std::env::var("BG_ONLY").is_ok() {
        return fb;
    }
    let mut cursor = 0usize;
    crate::designs::render_frame(design, &mut fb, &fonts, &theme, &mut st, true, &frame, &mut cursor);
    // RPM2=<n> renders a second, partial frame at another RPM (checks incremental redraws)
    if let Some(r2) = std::env::var("RPM2").ok().and_then(|v| v.parse::<f32>().ok()) {
        let frame2 = Frame { smooth_rpm: r2, disp_rpm: r2 as u32, ..frame };
        crate::designs::render_frame(design, &mut fb, &fonts, &theme, &mut st, false, &frame2, &mut cursor);
    }
    if crate::designs::has_bottom_band(design) {
        update_bottom_band(&mut fb, &fonts, &theme, &mut st, true, 125430.4, 42.7, true, false, design);
    }
    fb
}
