use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{Mutex, RwLock};

pub const LOGOKIT_BASE_URL: &str = "https://img.logokit.com/ticker";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogoContentType {
    Png,
    Svg,
    Webp,
}

impl LogoContentType {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Svg => "image/svg+xml; charset=utf-8",
            Self::Webp => "image/webp",
        }
    }

    fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Svg => "svg",
            Self::Webp => "webp",
        }
    }
}

/// Server-served ticker logo payload returned to API handlers (never includes API tokens).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoAsset {
    pub symbol: String,
    pub content_type: LogoContentType,
    pub bytes: Vec<u8>,
    pub is_monogram: bool,
}

/// Curated warm amber / slate / parchment palette pairs matched to Cream's visual identity.
const CREAM_PALETTE: [(&str, &str, &str, &str); 8] = [
    ("#262D35", "#1A2026", "#C88A3B", "#F6EFE2"),
    ("#332920", "#221B15", "#D49B4B", "#F7EFE0"),
    ("#2C353D", "#1E252C", "#B87A38", "#F4ECE0"),
    ("#3A2E23", "#261E17", "#DFAB5C", "#FAF4E8"),
    ("#243036", "#182126", "#C48D45", "#F3EBDC"),
    ("#322A25", "#211B18", "#CA8F42", "#F7F0E4"),
    ("#29323A", "#1C232A", "#D0994E", "#F5EDE0"),
    ("#3D3022", "#281F16", "#E2B266", "#FBF6EC"),
];

/// Returns the set of strictly fictional test tickers (real Alpaca companies are never synthetic).
pub fn synthetic_ticker_set() -> &'static HashSet<String> {
    static SET: OnceLock<HashSet<String>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "ALYN", "VYRO", "KELN", "OMBR", "ARQI", "THRN", "EYRN", "MBLN", "SEVO", "OVKA",
            "UTRA", "FAKEPACA",
        ]
        .into_iter()
        .map(String::from)
        .collect()
    })
}

/// Sanitizes an arbitrary ticker input to uppercase ASCII alphanumeric / dot / dash characters.
pub fn normalize_symbol(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_uppercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .take(12)
        .collect();
    if cleaned.is_empty() {
        "CR".to_string()
    } else {
        cleaned
    }
}

/// Generates a crisp, high-craft typographic monogram SVG matched to Cream's warm amber/slate palette.
pub fn render_monogram_svg(raw_symbol: &str) -> LogoAsset {
    let symbol = normalize_symbol(raw_symbol);
    let hash = fnv1a_hash(&symbol);
    let (bg_top, bg_bottom, ring, ink) = CREAM_PALETTE[(hash as usize) % CREAM_PALETTE.len()];

    let escaped = escape_xml(&symbol);
    let display = if symbol.len() <= 4 {
        escaped.clone()
    } else {
        escape_xml(&symbol[..4])
    };
    let (font_size, letter_spacing) = match display.len() {
        1 => (28, "0"),
        2 => (24, "1.2"),
        3 => (19, "1.1"),
        _ => (15, "0.9"),
    };

    let grad_id = format!("g{:x}", hash & 0xFFFF_FFFF);
    let accent_y = 48;
    let svg = format!(
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64" role="img" aria-label="{title}">"#,
            r#"<title>{title}</title>"#,
            r#"<defs>"#,
            r#"<linearGradient id="{grad_id}" x1="0%" y1="0%" x2="100%" y2="100%">"#,
            r#"<stop offset="0%" stop-color="{bg_top}"/>"#,
            r#"<stop offset="100%" stop-color="{bg_bottom}"/>"#,
            r#"</linearGradient>"#,
            r#"</defs>"#,
            r#"<rect x="1.5" y="1.5" width="61" height="61" rx="14" fill="url(#{grad_id})" stroke="{ring}" stroke-width="1.5" stroke-opacity="0.72"/>"#,
            r#"<rect x="5" y="5" width="54" height="54" rx="10.5" fill="none" stroke="{ink}" stroke-width="0.6" stroke-opacity="0.14"/>"#,
            r#"<line x1="20" y1="{accent_y}" x2="44" y2="{accent_y}" stroke="{ring}" stroke-width="1.75" stroke-linecap="round" stroke-opacity="0.85"/>"#,
            r#"<text x="32" y="34.5" text-anchor="middle" dominant-baseline="central" "#,
            r#"font-family="ui-sans-serif, -apple-system, BlinkMacSystemFont, 'SF Pro Display', 'Inter', sans-serif" "#,
            r#"font-size="{font_size}" font-weight="650" letter-spacing="{letter_spacing}" fill="{ink}">{display}</text>"#,
            r#"</svg>"#
        ),
        title = escaped,
        grad_id = grad_id,
        bg_top = bg_top,
        bg_bottom = bg_bottom,
        ring = ring,
        ink = ink,
        accent_y = accent_y,
        font_size = font_size,
        letter_spacing = letter_spacing,
        display = display,
    );

    LogoAsset {
        symbol,
        content_type: LogoContentType::Svg,
        bytes: svg.into_bytes(),
        is_monogram: true,
    }
}

fn fnv1a_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Permanently cached server-side ticker logo proxy using `LOGOKIT_API_KEY`.
/// Deduplicates concurrent requests per symbol and persists fetched assets to disk so each symbol
/// is requested from upstream at most once across process restarts.
#[derive(Clone)]
pub struct LogoProxy {
    api_key: Option<String>,
    base_url: String,
    cache_dir: Option<PathBuf>,
    http: reqwest::Client,
    cache: Arc<RwLock<HashMap<String, LogoAsset>>>,
    inflight_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>,
    synthetic_symbols: Arc<HashSet<String>>,
}

impl std::fmt::Debug for LogoProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogoProxy")
            .field("configured", &self.api_key.is_some())
            .field("base_url", &self.base_url)
            .field("cache_dir", &self.cache_dir)
            .finish()
    }
}

impl LogoProxy {
    /// Builds a `LogoProxy` reading `LOGOKIT_API_KEY` and persisting logos under `.cream-data/logos`.
    pub fn from_env() -> Self {
        let key = std::env::var("LOGOKIT_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let dir = std::env::var("CREAM_LOGO_CACHE_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".cream-data/logos"));
        Self::new(key).with_cache_dir(Some(dir))
    }

    pub fn new(api_key: Option<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            api_key,
            base_url: LOGOKIT_BASE_URL.to_string(),
            cache_dir: None,
            http,
            cache: Arc::new(RwLock::new(HashMap::new())),
            inflight_locks: Arc::new(Mutex::new(HashMap::new())),
            synthetic_symbols: Arc::new(synthetic_ticker_set().clone()),
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    pub fn with_cache_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.cache_dir = dir;
        self
    }

    pub fn is_configured(&self) -> bool {
        self.api_key.is_some()
    }

    pub fn is_synthetic_symbol(&self, symbol: &str) -> bool {
        self.synthetic_symbols.contains(&normalize_symbol(symbol))
    }

    /// Returns permanently cached PNG/WebP/SVG bytes for `symbol` so upstream LogoKit is requested at most once.
    pub async fn get_logo(&self, raw_symbol: &str) -> LogoAsset {
        let symbol = normalize_symbol(raw_symbol);

        // 1. Fast path: permanent in-memory cache
        if let Some(cached) = self.cache.read().await.get(&symbol).cloned() {
            return cached;
        }

        // 2. Per-symbol singleflight lock so concurrent callers never duplicate an upstream request
        let sym_lock = {
            let mut locks = self.inflight_locks.lock().await;
            locks
                .entry(symbol.clone())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = sym_lock.lock().await;

        // Re-check memory after acquiring singleflight lock
        if let Some(cached) = self.cache.read().await.get(&symbol).cloned() {
            return cached;
        }

        // 3. Check persistent on-disk cache across restarts
        if let Some(disk_asset) = self.load_from_disk(&symbol) {
            self.cache.write().await.insert(symbol, disk_asset.clone());
            return disk_asset;
        }

        let asset = if self.synthetic_symbols.contains(&symbol) {
            render_monogram_svg(&symbol)
        } else if let Some(ref key) = self.api_key {
            match self.fetch_from_logokit(&symbol, key).await {
                Some(fetched) => fetched,
                None => render_monogram_svg(&symbol),
            }
        } else {
            render_monogram_svg(&symbol)
        };

        self.persist_to_disk(&asset);
        self.cache.write().await.insert(symbol, asset.clone());
        asset
    }

    pub async fn cache_len(&self) -> usize {
        self.cache.read().await.len()
    }

    fn load_from_disk(&self, symbol: &str) -> Option<LogoAsset> {
        let dir = self.cache_dir.as_ref()?;
        for (ct, is_mono) in [
            (LogoContentType::Png, false),
            (LogoContentType::Webp, false),
            (LogoContentType::Svg, true),
        ] {
            let path = dir.join(format!("{symbol}.{}", ct.ext()));
            if let Ok(bytes) = std::fs::read(&path)
                && !bytes.is_empty()
            {
                return Some(LogoAsset {
                    symbol: symbol.to_string(),
                    content_type: ct,
                    bytes,
                    is_monogram: is_mono,
                });
            }
        }
        None
    }

    fn persist_to_disk(&self, asset: &LogoAsset) {
        let Some(ref dir) = self.cache_dir else {
            return;
        };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let path = dir.join(format!("{}.{}", asset.symbol, asset.content_type.ext()));
        let _ = std::fs::write(path, &asset.bytes);
    }

    async fn fetch_from_logokit(&self, symbol: &str, api_key: &str) -> Option<LogoAsset> {
        let endpoint = format!("{}/{}", self.base_url.trim_end_matches('/'), symbol);
        let mut url = url::Url::parse(&endpoint).ok()?;
        url.query_pairs_mut()
            .append_pair("token", api_key)
            .append_pair("size", "64")
            .append_pair("fallback", "404");

        let resp = self.http.get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let ct_header = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        let content_type = if ct_header.contains("image/svg") {
            LogoContentType::Svg
        } else if ct_header.contains("image/webp") {
            LogoContentType::Webp
        } else if ct_header.contains("image/png") {
            LogoContentType::Png
        } else {
            return None;
        };

        let bytes = resp.bytes().await.ok()?.to_vec();
        if bytes.is_empty() {
            return None;
        }

        Some(LogoAsset {
            symbol: symbol.to_string(),
            content_type,
            bytes,
            is_monogram: false,
        })
    }
}
