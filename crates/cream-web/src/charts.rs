use crate::format::{bps_polarity, escape_html, format_signed_pct, format_u64_commas, money_polarity};
use cream_core::accounting::PortfolioSummary;
use cream_core::domain::{Opportunity, TimelineActor};
use js_sys::Array;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use web_sys::{CanvasRenderingContext2d, Document, HtmlCanvasElement, HtmlElement};

pub struct ChartPalette {
    pub page: String,
    pub line: String,
    pub ink: String,
    pub quiet: String,
    pub focus: String,
    pub accent: String,
    pub glow: String,
    pub tint: String,
    pub gain: String,
    pub rise: String,
    pub loss: String,
    pub fall: String,
}

impl ChartPalette {
    pub fn from_document(doc: &Document) -> Self {
        let win = web_sys::window();
        let root_el = doc.document_element();
        let is_dark = match root_el.as_ref().and_then(|el| el.get_attribute("data-theme")).as_deref() {
            Some("dark") => true,
            Some("light") => false,
            _ => win
                .as_ref()
                .and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten())
                .map(|m| m.matches())
                .unwrap_or(false),
        };
        let style = win
            .as_ref()
            .and_then(|w| root_el.as_ref().and_then(|el| w.get_computed_style(el).ok().flatten()));

        // Canvas 2D does not parse unresolved `light-dark(...)` custom property strings, so resolve
        // exact Parchment / Espresso Obsidian tokens when CSS returns a `light-dark(...)` value.
        let read = |var: &str, light_fallback: &str, dark_fallback: &str| -> String {
            let fallback = if is_dark { dark_fallback } else { light_fallback };
            style
                .as_ref()
                .and_then(|s| s.get_property_value(var).ok())
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty() && !v.contains("light-dark(") && !v.contains("var("))
                .unwrap_or_else(|| fallback.to_string())
        };

        Self {
            page: read("--page", "#fffdf9", "#131110"),
            line: read("--line", "#e8e1d5", "#342f29"),
            ink: read("--ink", "#26211c", "#faf8f5"),
            quiet: read("--quiet", "#756d63", "#a69f95"),
            focus: read("--focus", "#d97706", "#f5a623"),
            accent: read("--accent", "#c26408", "#ffc46b"),
            glow: read("--glow", "#f5a623", "#f5a623"),
            tint: read("--tint", "#fff3dc", "#322518"),
            gain: read("--gain", "#166534", "#7ce0a1"),
            rise: read("--rise", "#1f8652", "#4ec487"),
            loss: read("--loss", "#a53028", "#ff9e95"),
            fall: read("--fall", "#c84b3e", "#ec7867"),
        }
    }
}

fn set_dash(ctx: &CanvasRenderingContext2d, segments: &[f64]) {
    let arr = Array::new();
    for &s in segments {
        arr.push(&JsValue::from_f64(s));
    }
    let _ = ctx.set_line_dash(&arr);
}

fn fill_rounded_rect(ctx: &CanvasRenderingContext2d, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    ctx.begin_path();
    ctx.move_to(x + r, y);
    ctx.line_to(x + w - r, y);
    ctx.quadratic_curve_to(x + w, y, x + w, y + r);
    ctx.line_to(x + w, y + h - r);
    ctx.quadratic_curve_to(x + w, y + h, x + w - r, y + h);
    ctx.line_to(x + r, y + h);
    ctx.quadratic_curve_to(x, y + h, x, y + h - r);
    ctx.line_to(x, y + r);
    ctx.quadratic_curve_to(x, y, x + r, y);
    ctx.close_path();
    ctx.fill();
}

fn prepare_canvas(canvas: &HtmlCanvasElement) -> Option<(CanvasRenderingContext2d, f64, f64)> {
    let rect = canvas.get_bounding_client_rect();
    let css_w = rect.width();
    let css_h = rect.height();
    if css_w < 20.0 || css_h < 20.0 {
        return None;
    }
    let dpr = web_sys::window()
        .map(|w| w.device_pixel_ratio().clamp(1.0, 3.0))
        .unwrap_or(1.0);
    let target_w = (css_w * dpr).round() as u32;
    let target_h = (css_h * dpr).round() as u32;
    if canvas.width() != target_w {
        canvas.set_width(target_w);
    }
    if canvas.height() != target_h {
        canvas.set_height(target_h);
    }
    let ctx = canvas
        .get_context("2d")
        .ok()
        .flatten()?
        .dyn_into::<CanvasRenderingContext2d>()
        .ok()?;
    let _ = ctx.set_transform(dpr, 0.0, 0.0, dpr, 0.0, 0.0);
    ctx.clear_rect(0.0, 0.0, css_w, css_h);
    Some((ctx, css_w, css_h))
}

/// Computes the series index corresponding to a pointer `offset_x` on the Opportunity Canvas.
pub fn opp_index_from_x(canvas: &HtmlCanvasElement, opp: &Opportunity, client_x: f64) -> Option<usize> {
    if opp.series.is_empty() {
        return None;
    }
    let rect = canvas.get_bounding_client_rect();
    let w = rect.width();
    if w < 80.0 {
        return None;
    }
    let pad_l = 4.0;
    let pad_r = 56.0;
    let plot_w = (w - pad_l - pad_r).max(1.0);
    let rel_x = (client_x - rect.left() - pad_l).clamp(0.0, plot_w);
    let frac = rel_x / plot_w;
    let max_idx = opp.series.len() - 1;
    Some((frac * max_idx as f64).round() as usize)
}

/// Computes the equity-curve index corresponding to a pointer `client_x` on the Portfolio Canvas.
pub fn equity_index_from_x(
    canvas: &HtmlCanvasElement,
    portfolio: &PortfolioSummary,
    client_x: f64,
) -> Option<usize> {
    if portfolio.equity_curve.is_empty() {
        return None;
    }
    let rect = canvas.get_bounding_client_rect();
    let w = rect.width();
    if w < 60.0 {
        return None;
    }
    let pad_l = 6.0;
    let pad_r = 52.0;
    let plot_w = (w - pad_l - pad_r).max(1.0);
    let rel_x = (client_x - rect.left() - pad_l).clamp(0.0, plot_w);
    let frac = rel_x / plot_w;
    let max_idx = portfolio.equity_curve.len() - 1;
    Some((frac * max_idx as f64).round() as usize)
}

/// Draws the High-DPI Opportunity Price & Volume Canvas with trigger, limit, invalidation stop,
/// fill markers, timeline replay spotlight, and interactive crosshair scrubbing.
pub fn draw_opportunity_chart(
    doc: &Document,
    opp: &Opportunity,
    hover_idx: Option<usize>,
    spotlight_chart_idx: Option<usize>,
    spotlight_label: Option<&str>,
) {
    let Some(el) = doc.get_element_by_id("opp-chart-canvas") else {
        return;
    };
    let Ok(canvas) = el.dyn_into::<HtmlCanvasElement>() else {
        return;
    };
    let Some((ctx, w, h)) = prepare_canvas(&canvas) else {
        return;
    };
    if opp.series.len() < 2 {
        return;
    }

    let pal = ChartPalette::from_document(doc);
    let is_up = opp.session_move_bps.0 >= 0;
    let stroke_col = if is_up { &pal.rise } else { &pal.fall };
    let text_col = if is_up { &pal.gain } else { &pal.loss };

    let pad_l = 4.0;
    let pad_r = 56.0;
    let pad_t = 28.0;
    let price_bottom = h - 60.0;
    let vol_baseline = h - 22.0;
    let plot_w = (w - pad_l - pad_r).max(40.0);
    let price_h = (price_bottom - pad_t).max(40.0);
    let max_vol_h = (vol_baseline - price_bottom - 4.0).clamp(18.0, 38.0);

    let prices: Vec<f64> = opp.series.iter().map(|p| p.price.as_f64()).collect();
    let mut min_p = prices.iter().copied().fold(f64::INFINITY, f64::min);
    let mut max_p = prices.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let raw_span = (max_p - min_p).max(0.04);

    let limit_val = opp.proposal.limit_price.as_f64();
    let stop_val = opp.proposal.stop_price.as_f64();
    let is_option = opp.instrument.is_option();

    let show_limit = !is_option && (limit_val >= min_p - raw_span * 0.4 && limit_val <= max_p + raw_span * 0.4);
    let show_stop = !is_option && (stop_val >= min_p - raw_span * 0.85 && stop_val <= max_p + raw_span * 0.85);

    if show_limit {
        min_p = min_p.min(limit_val);
        max_p = max_p.max(limit_val);
    }
    if show_stop {
        min_p = min_p.min(stop_val);
        max_p = max_p.max(stop_val);
    }
    let pad_price = (max_p - min_p).max(0.05) * 0.08;
    min_p -= pad_price;
    max_p += pad_price;
    let span_p = (max_p - min_p).max(0.01);

    let n = opp.series.len();
    let x_for = |idx: usize| -> f64 { pad_l + (idx as f64) * plot_w / ((n - 1) as f64) };
    let y_for = |px: f64| -> f64 { pad_t + price_h * (max_p - px) / span_p };

    let mono_font = r#"10.5px "JetBrains Mono", "Geist Mono", ui-monospace, monospace"#;
    let sans_bold = r#"600 11.5px "Plus Jakarta Sans", -apple-system, sans-serif"#;

    // 1. Invalidation Stop Shaded Danger Zone
    if show_stop {
        let stop_y = y_for(stop_val).clamp(pad_t, price_bottom);
        ctx.save();
        ctx.set_fill_style_str(&pal.fall);
        ctx.set_global_alpha(0.065);
        if opp.side.is_short() {
            ctx.fill_rect(pad_l, pad_t, plot_w, (stop_y - pad_t).max(0.0));
        } else {
            ctx.fill_rect(pad_l, stop_y, plot_w, (price_bottom - stop_y).max(0.0));
        }
        ctx.set_global_alpha(0.75);
        ctx.set_stroke_style_str(&pal.fall);
        ctx.set_line_width(1.0);
        set_dash(&ctx, &[4.0, 3.0]);
        ctx.begin_path();
        ctx.move_to(pad_l, stop_y);
        ctx.line_to(pad_l + plot_w, stop_y);
        ctx.stroke();

        // Compact inline Stop label on left
        set_dash(&ctx, &[]);
        ctx.set_global_alpha(0.92);
        ctx.set_font(mono_font);
        ctx.set_fill_style_str(&pal.loss);
        ctx.set_text_align("left");
        let stop_lbl = format!("Stop {}", opp.proposal.stop_price.format_usd());
        let label_y = if stop_y - 5.0 > pad_t + 10.0 {
            stop_y - 5.0
        } else {
            stop_y + 12.0
        };
        let _ = ctx.fill_text(&stop_lbl, pad_l + 4.0, label_y);
        ctx.restore();
    }

    // 2. Horizontal Dashed Price Grid + Right Axis Labels
    let last_px = *prices.last().unwrap_or(&0.0);
    let last_y = y_for(last_px);
    ctx.save();
    ctx.set_stroke_style_str(&pal.line);
    ctx.set_line_width(1.0);
    set_dash(&ctx, &[3.0, 3.0]);
    ctx.set_font(mono_font);
    ctx.set_fill_style_str(&pal.quiet);
    ctx.set_text_align("right");

    for step in 0..4 {
        let frac = (step as f64) / 3.0;
        let gy = pad_t + frac * price_h;
        let gval = max_p - frac * span_p;
        ctx.begin_path();
        ctx.move_to(pad_l, gy);
        ctx.line_to(pad_l + plot_w, gy);
        ctx.stroke();

        if (gy - last_y).abs() > 16.0 {
            let _ = ctx.fill_text(&format!("{gval:.2}"), w - 3.0, gy + 3.5);
        }
    }
    ctx.restore();

    // 3. Limit Price Guide
    if show_limit {
        let lim_y = y_for(limit_val).clamp(pad_t, price_bottom);
        ctx.save();
        ctx.set_stroke_style_str(&pal.accent);
        ctx.set_global_alpha(0.65);
        ctx.set_line_width(1.0);
        set_dash(&ctx, &[5.0, 4.0]);
        ctx.begin_path();
        ctx.move_to(pad_l, lim_y);
        ctx.line_to(pad_l + plot_w, lim_y);
        ctx.stroke();

        set_dash(&ctx, &[]);
        ctx.set_global_alpha(0.9);
        ctx.set_font(mono_font);
        ctx.set_fill_style_str(&pal.accent);
        ctx.set_text_align("left");
        let lim_lbl = format!("Limit {}", opp.proposal.limit_price.format_usd());
        let label_y = if lim_y - 5.0 > pad_t + 10.0 {
            lim_y - 5.0
        } else {
            lim_y + 12.0
        };
        let _ = ctx.fill_text(&lim_lbl, pad_l + 4.0, label_y);
        ctx.restore();
    }

    // 4. Vertical Gradient Wash Beneath Price Curve
    ctx.save();
    let grad = ctx.create_linear_gradient(0.0, pad_t, 0.0, price_bottom + 6.0);
    let _ = grad.add_color_stop(0.0, stroke_col);
    let _ = grad.add_color_stop(1.0, "transparent");
    ctx.set_fill_style_canvas_gradient(&grad);
    ctx.set_global_alpha(0.18);
    ctx.begin_path();
    ctx.move_to(x_for(0), y_for(prices[0]));
    for (i, &px) in prices.iter().enumerate().skip(1) {
        ctx.line_to(x_for(i), y_for(px));
    }
    ctx.line_to(x_for(n - 1), price_bottom + 4.0);
    ctx.line_to(x_for(0), price_bottom + 4.0);
    ctx.close_path();
    ctx.fill();
    ctx.restore();

    // 5. Color-Coded Volume Histogram Anchored at Baseline
    let max_vol = opp
        .series
        .iter()
        .map(|p| p.volume)
        .max()
        .unwrap_or(1)
        .max(1) as f64;
    let bar_slot = plot_w / ((n - 1) as f64);
    let bar_w = (bar_slot * 0.66).clamp(2.0, 8.0);
    let trig_idx = opp.trigger_index.min(n - 1);

    ctx.save();
    for (i, pt) in opp.series.iter().enumerate() {
        let bx = (x_for(i) - bar_w * 0.5).max(pad_l);
        let bh = ((pt.volume as f64) / max_vol * max_vol_h).max(2.0);
        let up_bar = i == 0 || prices[i] >= prices[i - 1];
        let is_trig = i == trig_idx;
        let is_hov = hover_idx == Some(i);
        let is_spot = spotlight_chart_idx == Some(i);

        let col = if is_trig || is_spot {
            &pal.focus
        } else if up_bar {
            &pal.rise
        } else {
            &pal.fall
        };
        ctx.set_fill_style_str(col);
        ctx.set_global_alpha(if is_trig || is_hov || is_spot { 0.95 } else { 0.34 });
        ctx.fill_rect(bx, vol_baseline - bh, bar_w, bh);
    }
    ctx.restore();

    // 6. Trigger Vertical Dashed Line & Header Label
    let trig_x = x_for(trig_idx);
    let trig_y = y_for(prices[trig_idx]);
    ctx.save();
    ctx.set_stroke_style_str(&pal.focus);
    ctx.set_line_width(1.1);
    set_dash(&ctx, &[3.0, 3.0]);
    ctx.begin_path();
    ctx.move_to(trig_x, 20.0);
    ctx.line_to(trig_x, vol_baseline);
    ctx.stroke();

    set_dash(&ctx, &[]);
    ctx.set_font(sans_bold);
    ctx.set_fill_style_str(&pal.accent);
    let trig_lbl = if w < 460.0 {
        "Trigger".to_string()
    } else {
        format!("Trigger {}", opp.detected_et)
    };
    let clamped_tx = trig_x.clamp(pad_l + 52.0, pad_l + plot_w - 52.0);
    ctx.set_text_align("center");
    let _ = ctx.fill_text(&trig_lbl, clamped_tx, 13.0);
    ctx.restore();

    // 7. Smooth Price Line
    ctx.save();
    ctx.set_stroke_style_str(stroke_col);
    ctx.set_line_width(2.0);
    ctx.set_line_join("round");
    ctx.set_line_cap("round");
    ctx.begin_path();
    ctx.move_to(x_for(0), y_for(prices[0]));
    for (i, &px) in prices.iter().enumerate().skip(1) {
        ctx.line_to(x_for(i), y_for(px));
    }
    ctx.stroke();
    ctx.restore();

    // 8. Trigger Glowing Node
    ctx.save();
    ctx.set_fill_style_str(&pal.glow);
    ctx.set_global_alpha(0.24);
    ctx.begin_path();
    let _ = ctx.arc(trig_x, trig_y, 9.5, 0.0, std::f64::consts::TAU);
    ctx.fill();

    ctx.set_global_alpha(1.0);
    ctx.set_fill_style_str(&pal.focus);
    ctx.set_stroke_style_str(&pal.page);
    ctx.set_line_width(2.0);
    ctx.begin_path();
    let _ = ctx.arc(trig_x, trig_y, 4.6, 0.0, std::f64::consts::TAU);
    ctx.fill();
    ctx.stroke();
    ctx.restore();

    // 9. Fill Markers (Diamonds for PartialFill / Filled timeline steps!)
    if opp.status.is_filled() && !is_option {
        let entry_y = y_for(opp.entry_price.as_f64()).clamp(pad_t, price_bottom);
        let fill_indices: Vec<usize> = opp
            .timeline
            .iter()
            .filter(|ev| matches!(ev.actor, TimelineActor::PartialFill | TimelineActor::Filled))
            .filter_map(|ev| ev.chart_index)
            .map(|idx| idx.min(n - 1))
            .collect();

        ctx.save();
        for fidx in fill_indices {
            let fx = x_for(fidx);
            let r = 5.0;
            ctx.begin_path();
            ctx.move_to(fx, entry_y - r);
            ctx.line_to(fx + r, entry_y);
            ctx.line_to(fx, entry_y + r);
            ctx.line_to(fx - r, entry_y);
            ctx.close_path();
            ctx.set_fill_style_str(&pal.rise);
            ctx.fill();
            ctx.set_stroke_style_str(&pal.page);
            ctx.set_line_width(1.6);
            ctx.stroke();
        }
        ctx.restore();
    }

    // 10. Timeline Replay / Step Spotlight Halo
    if let Some(spot_idx_raw) = spotlight_chart_idx {
        let sidx = spot_idx_raw.min(n - 1);
        let sx = x_for(sidx);
        let sy = y_for(prices[sidx]);

        ctx.save();
        ctx.set_stroke_style_str(&pal.focus);
        ctx.set_global_alpha(0.5);
        ctx.set_line_width(1.2);
        ctx.begin_path();
        ctx.move_to(sx, pad_t);
        ctx.line_to(sx, vol_baseline);
        ctx.stroke();

        // Double glowing halo
        ctx.set_fill_style_str(&pal.glow);
        ctx.set_global_alpha(0.22);
        ctx.begin_path();
        let _ = ctx.arc(sx, sy, 13.0, 0.0, std::f64::consts::TAU);
        ctx.fill();

        ctx.set_global_alpha(0.85);
        ctx.set_stroke_style_str(&pal.focus);
        ctx.set_line_width(2.0);
        ctx.begin_path();
        let _ = ctx.arc(sx, sy, 7.5, 0.0, std::f64::consts::TAU);
        ctx.stroke();

        ctx.set_global_alpha(1.0);
        ctx.set_fill_style_str(&pal.focus);
        ctx.begin_path();
        let _ = ctx.arc(sx, sy, 3.5, 0.0, std::f64::consts::TAU);
        ctx.fill();

        if let Some(lbl) = spotlight_label {
            ctx.set_font(sans_bold);
            let pill_w = (lbl.len() as f64 * 6.8 + 14.0).clamp(54.0, 128.0);
            let px = (sx - pill_w / 2.0).clamp(pad_l + 2.0, pad_l + plot_w - pill_w - 2.0);
            let py = (sy - 26.0).max(pad_t + 2.0);
            ctx.set_fill_style_str(&pal.tint);
            fill_rounded_rect(&ctx, px, py, pill_w, 18.0, 4.0);
            ctx.set_fill_style_str(&pal.accent);
            ctx.set_text_align("center");
            let _ = ctx.fill_text(lbl, px + pill_w / 2.0, py + 12.5);
        }
        ctx.restore();
    }

    // 11. Last Price Dot & Right Axis Pill
    let end_x = x_for(n - 1);
    ctx.save();
    ctx.set_fill_style_str(stroke_col);
    ctx.begin_path();
    let _ = ctx.arc(end_x, last_y, 3.2, 0.0, std::f64::consts::TAU);
    ctx.fill();

    let pill_w = 50.0;
    let pill_h = 20.0;
    let pill_x = w - pill_w;
    let pill_y = (last_y - pill_h / 2.0).clamp(pad_t - 6.0, price_bottom - pill_h + 6.0);
    ctx.set_global_alpha(0.14);
    ctx.set_fill_style_str(stroke_col);
    fill_rounded_rect(&ctx, pill_x, pill_y, pill_w, pill_h, 4.0);

    ctx.set_global_alpha(1.0);
    ctx.set_font(r#"600 10.5px "JetBrains Mono", "Geist Mono", ui-monospace, monospace"#);
    ctx.set_fill_style_str(text_col);
    ctx.set_text_align("center");
    let _ = ctx.fill_text(&format!("{last_px:.2}"), pill_x + pill_w / 2.0, pill_y + 13.5);
    ctx.restore();

    // 12. Volume Baseline & X-Axis ET Time Ticks
    ctx.save();
    ctx.set_stroke_style_str(&pal.line);
    ctx.set_line_width(1.0);
    ctx.begin_path();
    ctx.move_to(pad_l, vol_baseline + 0.5);
    ctx.line_to(pad_l + plot_w + 3.0, vol_baseline + 0.5);
    ctx.stroke();

    ctx.set_font(mono_font);
    ctx.set_fill_style_str(&pal.quiet);
    let ticks = if w < 460.0 { 3usize } else { 5usize };
    for t in 0..ticks {
        let frac = (t as f64) / ((ticks - 1) as f64);
        let idx = ((frac * ((n - 1) as f64)).round() as usize).min(n - 1);
        let tx = x_for(idx);
        let align = if t == 0 {
            "left"
        } else if t == ticks - 1 {
            "right"
        } else {
            "center"
        };
        ctx.set_text_align(align);
        let short_t = opp.series[idx].time_et.get(0..5).unwrap_or(&opp.series[idx].time_et);
        let _ = ctx.fill_text(short_t, tx, h - 5.0);
    }
    ctx.restore();

    // 13. Live Pointer Crosshair Scrubbing & Precision Readout Pill
    if let Some(readout_el) = doc
        .get_element_by_id("opp-chart-readout")
        .and_then(|e| e.dyn_into::<HtmlElement>().ok())
    {
        if let Some(hidx_raw) = hover_idx {
            let hidx = hidx_raw.min(n - 1);
            let hx = x_for(hidx);
            let hy = y_for(prices[hidx]);

            ctx.save();
            ctx.set_stroke_style_str(&pal.quiet);
            ctx.set_global_alpha(0.55);
            ctx.set_line_width(1.0);
            set_dash(&ctx, &[2.0, 2.0]);
            ctx.begin_path();
            ctx.move_to(hx, pad_t);
            ctx.line_to(hx, vol_baseline);
            ctx.move_to(pad_l, hy);
            ctx.line_to(pad_l + plot_w, hy);
            ctx.stroke();

            set_dash(&ctx, &[]);
            ctx.set_global_alpha(1.0);
            ctx.set_fill_style_str(&pal.ink);
            ctx.set_stroke_style_str(&pal.page);
            ctx.set_line_width(2.0);
            ctx.begin_path();
            let _ = ctx.arc(hx, hy, 4.4, 0.0, std::f64::consts::TAU);
            ctx.fill();
            ctx.stroke();
            ctx.restore();

            let pt = &opp.series[hidx];
            let trig_px = prices[trig_idx].max(0.01);
            let delta_bps = (((prices[hidx] - trig_px) / trig_px) * 10_000.0).round() as i64;
            let delta_str = if delta_bps > 0 {
                format!("+{delta_bps} bps")
            } else if delta_bps < 0 {
                format!("−{} bps", delta_bps.unsigned_abs())
            } else {
                "0 bps".to_string()
            };
            let delta_cls = bps_polarity(delta_bps);
            let html = format!(
                r#"<span class="r-time num">{} ET</span><span class="r-px num">{}</span><span class="num {delta_cls}">{delta_str} vs trig</span><span class="r-time num">Vol {}</span>"#,
                escape_html(&pt.time_et),
                pt.price.format_usd(),
                format_u64_commas(pt.volume),
            );
            readout_el.set_inner_html(&html);
            readout_el.set_hidden(false);
        } else {
            readout_el.set_hidden(true);
        }
    }
}

/// Draws the Portfolio Dual-Zone Interactive Canvas:
/// - Upper 68%: Cumulative realized P&L + `$10,000` baseline hairline
/// - Lower 28%: Underwater drawdown ribbon (`0%` downward to `-max_dd%`)
/// - Pointer hover scrubbing updates `#eq-chart-readout` with symbol, date, equity, P&L, and drawdown %.
pub fn draw_portfolio_chart(
    doc: &Document,
    portfolio: &PortfolioSummary,
    hover_idx: Option<usize>,
) {
    let Some(el) = doc.get_element_by_id("eq-chart-canvas") else {
        return;
    };
    let Ok(canvas) = el.dyn_into::<HtmlCanvasElement>() else {
        return;
    };
    let Some((ctx, w, h)) = prepare_canvas(&canvas) else {
        return;
    };
    let curve = &portfolio.equity_curve;
    if curve.len() < 2 {
        return;
    }

    let pal = ChartPalette::from_document(doc);
    let pad_l = 6.0;
    let pad_r = 52.0;
    let plot_w = (w - pad_l - pad_r).max(40.0);

    let eq_top = 12.0;
    let eq_bottom = (h * 0.62).floor();
    let dd_top = eq_bottom + 14.0;
    let dd_bottom = h - 10.0;

    let n = curve.len();
    let x_for = |i: usize| -> f64 { pad_l + (i as f64) * plot_w / ((n - 1) as f64) };

    let reals: Vec<f64> = curve.iter().map(|p| p.cumulative_realized.as_f64()).collect();
    let mut min_r = reals.iter().copied().fold(0.0_f64, f64::min);
    let mut max_r = reals.iter().copied().fold(0.0_f64, f64::max);
    let span_r = (max_r - min_r).max(1.0);
    min_r -= span_r * 0.12;
    max_r += span_r * 0.12;
    let eq_span = (max_r - min_r).max(1.0);
    let y_eq = |val: f64| -> f64 { eq_top + (eq_bottom - eq_top) * (max_r - val) / eq_span };

    let zero_y = y_eq(0.0);
    let mono_font = r#"10px "JetBrains Mono", "Geist Mono", ui-monospace, monospace"#;

    // 1. $10,000 Baseline Hairline
    ctx.save();
    ctx.set_stroke_style_str(&pal.quiet);
    ctx.set_global_alpha(0.55);
    ctx.set_line_width(1.0);
    set_dash(&ctx, &[3.0, 3.0]);
    ctx.begin_path();
    ctx.move_to(pad_l, zero_y);
    ctx.line_to(pad_l + plot_w, zero_y);
    ctx.stroke();

    set_dash(&ctx, &[]);
    ctx.set_global_alpha(0.85);
    ctx.set_font(mono_font);
    ctx.set_fill_style_str(&pal.quiet);
    ctx.set_text_align("right");
    let _ = ctx.fill_text("$10k", w - 3.0, zero_y + 3.0);
    ctx.restore();

    // 2. Soft Fill Wash to Baseline
    ctx.save();
    let grad = ctx.create_linear_gradient(0.0, eq_top, 0.0, eq_bottom);
    let _ = grad.add_color_stop(0.0, &pal.focus);
    let _ = grad.add_color_stop(1.0, "transparent");
    ctx.set_fill_style_canvas_gradient(&grad);
    ctx.set_global_alpha(0.16);
    ctx.begin_path();
    ctx.move_to(x_for(0), zero_y);
    for (i, &r) in reals.iter().enumerate() {
        ctx.line_to(x_for(i), y_eq(r));
    }
    ctx.line_to(x_for(n - 1), zero_y);
    ctx.close_path();
    ctx.fill();
    ctx.restore();

    // 3. Equity Curve Line
    ctx.save();
    ctx.set_stroke_style_str(&pal.focus);
    ctx.set_line_width(2.0);
    ctx.set_line_join("round");
    ctx.set_line_cap("round");
    ctx.begin_path();
    ctx.move_to(x_for(0), y_eq(reals[0]));
    for (i, &r) in reals.iter().enumerate().skip(1) {
        ctx.line_to(x_for(i), y_eq(r));
    }
    ctx.stroke();

    // End dot
    let last_r = *reals.last().unwrap_or(&0.0);
    ctx.set_fill_style_str(&pal.focus);
    ctx.begin_path();
    let _ = ctx.arc(x_for(n - 1), y_eq(last_r), 3.0, 0.0, std::f64::consts::TAU);
    ctx.fill();
    ctx.restore();

    // 4. Underwater Drawdown Zone
    let max_dd = curve
        .iter()
        .map(|p| p.drawdown_pct)
        .fold(0.05_f64, f64::max)
        * 1.15;
    let y_dd = |dd: f64| -> f64 { dd_top + (dd_bottom - dd_top) * (dd / max_dd).clamp(0.0, 1.0) };

    ctx.save();
    // Top 0% drawdown divider rule
    ctx.set_stroke_style_str(&pal.line);
    ctx.set_line_width(1.0);
    ctx.begin_path();
    ctx.move_to(pad_l, dd_top);
    ctx.line_to(pad_l + plot_w, dd_top);
    ctx.stroke();

    // Drawdown area fill
    ctx.set_fill_style_str(&pal.fall);
    ctx.set_global_alpha(0.18);
    ctx.begin_path();
    ctx.move_to(x_for(0), dd_top);
    for (i, pt) in curve.iter().enumerate() {
        ctx.line_to(x_for(i), y_dd(pt.drawdown_pct));
    }
    ctx.line_to(x_for(n - 1), dd_top);
    ctx.close_path();
    ctx.fill();

    // Drawdown stroke
    ctx.set_global_alpha(0.85);
    ctx.set_stroke_style_str(&pal.fall);
    ctx.set_line_width(1.25);
    ctx.begin_path();
    ctx.move_to(x_for(0), y_dd(curve[0].drawdown_pct));
    for (i, pt) in curve.iter().enumerate().skip(1) {
        ctx.line_to(x_for(i), y_dd(pt.drawdown_pct));
    }
    ctx.stroke();

    // Drawdown max label on right
    ctx.set_font(mono_font);
    ctx.set_fill_style_str(&pal.loss);
    ctx.set_text_align("right");
    let _ = ctx.fill_text(&format!("−{:.2}%", portfolio.max_drawdown_pct), w - 3.0, dd_bottom);
    ctx.restore();

    // 5. Interactive Crosshair Scrubbing across both zones
    if let Some(readout_el) = doc
        .get_element_by_id("eq-chart-readout")
        .and_then(|e| e.dyn_into::<HtmlElement>().ok())
    {
        if let Some(hidx_raw) = hover_idx {
            let hidx = hidx_raw.min(n - 1);
            let pt = &curve[hidx];
            let hx = x_for(hidx);
            let hy_eq = y_eq(reals[hidx]);
            let hy_dd = y_dd(pt.drawdown_pct);

            ctx.save();
            ctx.set_stroke_style_str(&pal.quiet);
            ctx.set_global_alpha(0.55);
            ctx.set_line_width(1.0);
            set_dash(&ctx, &[2.0, 2.0]);
            ctx.begin_path();
            ctx.move_to(hx, eq_top);
            ctx.line_to(hx, dd_bottom);
            ctx.stroke();

            set_dash(&ctx, &[]);
            ctx.set_global_alpha(1.0);
            ctx.set_fill_style_str(&pal.focus);
            ctx.set_stroke_style_str(&pal.page);
            ctx.set_line_width(2.0);
            ctx.begin_path();
            let _ = ctx.arc(hx, hy_eq, 4.2, 0.0, std::f64::consts::TAU);
            ctx.fill();
            ctx.stroke();

            ctx.set_fill_style_str(&pal.fall);
            ctx.begin_path();
            let _ = ctx.arc(hx, hy_dd, 3.4, 0.0, std::f64::consts::TAU);
            ctx.fill();
            ctx.stroke();
            ctx.restore();

            let pnl_cls = money_polarity(pt.cumulative_realized);
            let dd_str = if pt.drawdown_pct > 0.004 {
                format_signed_pct(-pt.drawdown_pct)
            } else {
                "0.00%".to_string()
            };
            let html = format!(
                r#"<span class="r-px">{}</span><span class="r-time num">{}</span><span class="r-px num">{}</span><span class="num {pnl_cls}">{}</span><span class="num bad">DD {dd_str}</span>"#,
                escape_html(&pt.label),
                escape_html(&pt.date_iso),
                pt.equity.format_usd(),
                pt.cumulative_realized.format_signed_usd(),
            );
            readout_el.set_inner_html(&html);
            readout_el.set_hidden(false);
        } else {
            readout_el.set_hidden(true);
        }
    }
}

/// Generates a crisp inline SVG sparkline for an Opportunity rail row.
pub fn sparkline_svg(opp: &Opportunity) -> String {
    if opp.series.len() < 2 {
        return String::new();
    }
    let vals: Vec<f64> = opp.series.iter().map(|p| p.price.as_f64()).collect();
    let min = vals.iter().copied().fold(f64::INFINITY, f64::min);
    let max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = (max - min).max(0.001);
    let w = 64.0;
    let h = 24.0;
    let last_idx = (vals.len() - 1) as f64;

    let mut d = String::with_capacity(vals.len() * 11);
    for (i, &v) in vals.iter().enumerate() {
        let x = 2.0 + (i as f64) * w / last_idx;
        let y = 3.0 + h * (max - v) / span;
        if i == 0 {
            d.push_str(&format!("M{x:.1} {y:.1}"));
        } else {
            d.push_str(&format!(" L{x:.1} {y:.1}"));
        }
    }
    let stroke = if opp.session_move_bps.0 >= 0 {
        "var(--rise)"
    } else {
        "var(--fall)"
    };
    format!(
        r#"<svg aria-hidden="true" viewBox="0 0 68 30" width="68" height="30"><path d="{d}" fill="none" stroke="{stroke}" stroke-linejoin="round" stroke-linecap="round" stroke-width="1.5"/></svg>"#
    )
}
