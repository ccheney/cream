use cream_core::money::Money;

/// Strictly escapes text for safe HTML interpolation.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Returns `"good"`, `"bad"`, or `""` for a signed monetary value.
pub fn money_polarity(m: Money) -> &'static str {
    if m.is_positive() {
        "good"
    } else if m.is_negative() {
        "bad"
    } else {
        ""
    }
}

/// Returns `"good"`, `"bad"`, or `""` for a signed basis-point integer.
pub fn bps_polarity(bps: i64) -> &'static str {
    if bps > 0 {
        "good"
    } else if bps < 0 {
        "bad"
    } else {
        ""
    }
}

/// Formats signed percentage with Unicode minus, e.g. `−0.04%` or `+1.80%`.
pub fn format_signed_pct(pct: f64) -> String {
    if pct.abs() < 0.005 {
        "0.00%".to_string()
    } else if pct < 0.0 {
        format!("−{:.2}%", pct.abs())
    } else {
        format!("+{pct:.2}%")
    }
}

/// Formats signed share/contract quantity with Unicode minus for shorts.
pub fn format_signed_qty(qty: i64) -> String {
    if qty < 0 {
        format!("−{}", qty.unsigned_abs())
    } else {
        qty.to_string()
    }
}

/// Formats millisecond ages cleanly (`53 ms`, `2.4 s`).
pub fn format_age_ms(ms: u64) -> String {
    if ms >= 1000 {
        format!("{:.1} s", (ms as f64) / 1000.0)
    } else {
        format!("{ms} ms")
    }
}

/// Formats an integer with ASCII comma thousands separators.
pub fn format_u64_commas(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

/// Formats signed percentage with 1 decimal and Unicode minus, e.g. `+12.4%` or `−6.1%`.
pub fn format_signed_1dp_pct(pct: f64) -> String {
    if pct.abs() < 0.05 {
        "0.0%".to_string()
    } else if pct < 0.0 {
        format!("−{:.1}%", pct.abs())
    } else {
        format!("+{pct:.1}%")
    }
}

/// Formats a USD amount compactly for badges and liquidity metadata (e.g. `$420k`, `$1.4M`, `$850`).
pub fn format_compact_usd(usd: f64) -> String {
    if !usd.is_finite() {
        return "$0".to_string();
    }
    let sign = if usd < 0.0 { "−" } else { "" };
    let v = usd.abs();
    if v >= 1_000_000_000.0 {
        format!("{sign}${:.1}B", v / 1_000_000_000.0)
    } else if v >= 100_000_000.0 {
        format!("{sign}${:.0}M", v / 1_000_000.0)
    } else if v >= 1_000_000.0 {
        format!("{sign}${:.1}M", v / 1_000_000.0)
    } else if v >= 100_000.0 {
        format!("{sign}${:.0}k", v / 1_000.0)
    } else if v >= 1_000.0 {
        format!("{sign}${:.1}k", v / 1_000.0)
    } else {
        format!("{sign}${v:.0}")
    }
}

/// Formats share counts compactly (e.g. `14.2M`, `420k`, `8,450`).
pub fn format_compact_shares(shares: u64) -> String {
    let v = shares as f64;
    if shares >= 1_000_000_000 {
        format!("{:.2}B", v / 1_000_000_000.0)
    } else if shares >= 1_000_000 {
        format!("{:.1}M", v / 1_000_000.0)
    } else if shares >= 100_000 {
        format!("{:.0}k", v / 1_000.0)
    } else if shares >= 10_000 {
        format!("{:.1}k", v / 1_000.0)
    } else {
        format_u64_commas(shares)
    }
}

/// Formats a holding horizon stored in minutes cleanly (`21d` for multi-day swings, `45 min` for intraday).
pub fn format_horizon_minutes(mins: u32) -> String {
    if mins >= 1440 {
        let days = (mins + 720) / 1440;
        format!("{days}d")
    } else if mins >= 120 && mins.is_multiple_of(60) {
        format!("{}h", mins / 60)
    } else {
        format!("{mins} min")
    }
}

/// Accepts only well-formed `https://` URLs with no whitespace or control characters.
pub fn sanitize_https_url(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    if trimmed.starts_with("https://")
        && trimmed.len() > "https://".len()
        && !trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        Some(trimmed)
    } else {
        None
    }
}

/// Truncates UTF-8 prose cleanly at `max_chars`, appending `…` when trimmed.
pub fn truncate_text(input: &str, max_chars: usize) -> String {
    let trimmed = input.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    if let Some(pos) = out.rfind(char::is_whitespace)
        && pos > max_chars / 2
    {
        out.truncate(pos);
    }
    out.push('…');
    out
}

/// Formats micro-USD inference costs cleanly (e.g., `+$0.000124`).
pub fn format_micro_usd_delta(usd: f64) -> String {
    if usd >= 0.0 {
        format!("+${usd:.6}")
    } else {
        format!("−${:.6}", usd.abs())
    }
}

/// Deterministic warm/editorial hue derived from a ticker symbol.
pub fn symbol_hue(symbol: &str) -> u32 {
    let mut hash: u32 = 2166136261;
    for b in symbol.bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(16777619);
    }
    // Keep hues rich and harmonious with parchment/espresso
    let palette_hues: [u32; 8] = [42, 65, 145, 200, 250, 295, 22, 175];
    palette_hues[(hash as usize) % palette_hues.len()]
}

/// Maps a voter family or model ID to its canonical company domain for LogoKit brand icons.
pub fn voter_brand_domain(family: &str, model_id: &str) -> Option<&'static str> {
    let f = family.to_ascii_lowercase();
    let m = model_id.to_ascii_lowercase();
    if f.contains("typesafe") || m.starts_with("typesafe/") {
        Some("typesafe.ai")
    } else if f.contains("anthropic") || m.starts_with("anthropic/") {
        Some("anthropic.com")
    } else if f.contains("x-ai")
        || f.contains("xai")
        || f.contains("grok")
        || m.starts_with("x-ai/")
    {
        Some("x.ai")
    } else if f.contains("openai") || m.starts_with("openai/") {
        Some("openai.com")
    } else if f.contains("google") || m.starts_with("google/") {
        Some("google.com")
    } else if f.contains("microsoft") || m.starts_with("microsoft/") {
        Some("microsoft.com")
    } else if f.contains("liquid") || m.starts_with("liquid/") {
        Some("liquid.ai")
    } else if f.contains("perplexity") || m.starts_with("perplexity/") {
        Some("perplexity.ai")
    } else {
        None
    }
}

/// Renders a crisp symbol avatar backed by LogoKit (`https://img.logokit.com/ticker/<SYMBOL>`)
/// when a publishable token is available, cached permanently on first fetch by `/sw.js`,
/// with instant monogram fallback when unavailable or missing (404 cached once).
pub fn symbol_avatar_html(
    symbol: &str,
    size_class: &str,
    logokit_token: Option<&str>,
    failed_logos: &std::collections::HashSet<String>,
) -> String {
    let clean = escape_html(symbol);
    let monogram: String = symbol.chars().take(2).collect();
    let monogram_esc = escape_html(&monogram);
    let hue = symbol_hue(symbol);
    let key = format!("ticker:{}", symbol.to_ascii_uppercase());

    let img_html = if failed_logos.contains(&key) {
        String::new()
    } else if let Some(token) = logokit_token.filter(|t| !t.is_empty()) {
        format!(
            r#"<img data-logo-key="{}" src="https://img.logokit.com/ticker/{}?token={}&amp;size=64&amp;fallback=404" referrerpolicy="origin" alt="" loading="lazy" decoding="async">"#,
            escape_html(&key),
            clean,
            escape_html(token),
        )
    } else {
        format!(
            r#"<img data-logo-key="{}" src="/api/v1/logo/{clean}" alt="" loading="lazy" decoding="async">"#,
            escape_html(&key),
        )
    };

    format!(
        r#"<span class="sym-avatar {size_class}" style="--sym-hue:{hue}" aria-hidden="true">{monogram_esc}{img_html}</span>"#
    )
}

/// Renders a compact brand logo badge via LogoKit (`https://img.logokit.com/<domain>`) cached once by `/sw.js`.
pub fn brand_logo_html(
    domain: &str,
    label: &str,
    logokit_token: Option<&str>,
    failed_logos: &std::collections::HashSet<String>,
) -> String {
    let key = format!("domain:{}", domain.to_ascii_lowercase());
    let Some(token) = logokit_token.filter(|t| !t.is_empty()) else {
        return String::new();
    };
    if failed_logos.contains(&key) {
        return String::new();
    }
    format!(
        r#"<span class="brand-logo" aria-hidden="true"><img data-logo-key="{}" src="https://img.logokit.com/{}?token={}&amp;size=64&amp;fallback=404" referrerpolicy="origin" alt="{}" loading="lazy" decoding="async"></span>"#,
        escape_html(&key),
        escape_html(domain),
        escape_html(token),
        escape_html(label),
    )
}

/// Syntax-highlights pretty-printed JSON into safe escaped HTML spans.
pub fn highlight_json(json: &str) -> String {
    let bytes = json.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(len * 2);

    while i < len {
        let b = bytes[i];
        match b {
            b'"' => {
                // Parse full JSON string token
                let start = i;
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(len);
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                let token = &json[start..i];
                // Peek ahead past whitespace for ':' to classify object key vs string value
                let mut k = i;
                while k < len && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                let cls = if k < len && bytes[k] == b':' { "jk" } else { "js" };
                out.push_str(r#"<span class=""#);
                out.push_str(cls);
                out.push_str(r#"">"#);
                out.push_str(&escape_html(token));
                out.push_str("</span>");
            }
            b'{' | b'}' | b'[' | b']' | b':' | b',' => {
                out.push_str(r#"<span class="jp">"#);
                out.push(b as char);
                out.push_str("</span>");
                i += 1;
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                i += 1;
                while i < len
                    && matches!(
                        bytes[i],
                        b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
                    )
                {
                    i += 1;
                }
                out.push_str(r#"<span class="jn">"#);
                out.push_str(&json[start..i]);
                out.push_str("</span>");
            }
            b't' if json[i..].starts_with("true") => {
                out.push_str(r#"<span class="jb">true</span>"#);
                i += 4;
            }
            b'f' if json[i..].starts_with("false") => {
                out.push_str(r#"<span class="jb">false</span>"#);
                i += 5;
            }
            b'n' if json[i..].starts_with("null") => {
                out.push_str(r#"<span class="jb">null</span>"#);
                i += 4;
            }
            _ => {
                // Whitespace / UTF-8 continuation
                let ch = json[i..].chars().next().unwrap_or(' ');
                match ch {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    _ => out.push(ch),
                }
                i += ch.len_utf8();
            }
        }
    }

    out
}
