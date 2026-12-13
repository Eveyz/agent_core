use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_trait::async_trait;
use rand::Rng;
use serde_json::{Value, json};

use super::Tool;

mod error;
mod html;

use error::{format_http_error, format_http_status, is_image_content_type, upgrade_to_https};
use html::{
    RobotsCache, build_browser_headers, check_robots_cached, extract_meta, extract_og_image,
    extract_readable,
};

/// Hard cap on downloaded HTTP response body bytes (5 MB) so binary or runaway
/// responses never consume unbounded RAM before HTML extraction.
const MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024;

/// Resolve the page's Open Graph / Twitter card image to an absolute URL.
/// Extraction panics (e.g. from malformed HTML) are swallowed so callers
/// never take down a Tokio worker.
pub fn resolve_og_image(html: &str, page_url: &str) -> Option<String> {
    let raw =
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extract_og_image(html))) {
            Ok(v) => v?,
            Err(_) => {
                tracing::warn!("webfetch: og:image extraction panicked");
                return None;
            }
        };
    Some(absolutize_url(page_url, &raw))
}

fn absolutize_url(base: &str, href: &str) -> String {
    let trimmed = href.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    if let Ok(base_url) = reqwest::Url::parse(base) {
        if let Ok(joined) = base_url.join(trimmed) {
            return joined.to_string();
        }
    }
    trimmed.to_string()
}

// ─────────────────────────────────────────────────────────────────────
// User-Agent profiles — each UA comes with matching Client Hints
// so the full fingerprint is consistent. Weights control selection.
// ─────────────────────────────────────────────────────────────────────

struct UaProfile {
    ua: &'static str,
    brands: &'static str,   // sec-ch-ua
    platform: &'static str, // sec-ch-ua-platform
    mobile: &'static str,   // sec-ch-ua-mobile
    weight: f64,
}

/// Heavily weighted toward Chrome desktop (~70%) — the most common
/// real browser fingerprint on the web today.
const UA_PROFILES: &[UaProfile] = &[
    // ── Chrome 126 Desktop ────────────────────────────────────────
    UaProfile {
        ua: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
        brands: "\"Not/A)Brand\";v=\"99\", \"Google Chrome\";v=\"126\", \"Chromium\";v=\"126\"",
        platform: "\"macOS\"",
        mobile: "?0",
        weight: 0.30,
    },
    UaProfile {
        ua: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
        brands: "\"Not/A)Brand\";v=\"99\", \"Google Chrome\";v=\"126\", \"Chromium\";v=\"126\"",
        platform: "\"Windows\"",
        mobile: "?0",
        weight: 0.25,
    },
    UaProfile {
        ua: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
        brands: "\"Not/A)Brand\";v=\"99\", \"Google Chrome\";v=\"126\", \"Chromium\";v=\"126\"",
        platform: "\"Linux\"",
        mobile: "?0",
        weight: 0.15,
    },
    // ── Firefox Desktop ───────────────────────────────────────────
    UaProfile {
        ua: "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:127.0) Gecko/20100101 Firefox/127.0",
        brands: "\"Firefox\";v=\"127\", \"Not)A;Brand\";v=\"99\"",
        platform: "\"Windows\"",
        mobile: "?0",
        weight: 0.10,
    },
    UaProfile {
        ua: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:127.0) Gecko/20100101 Firefox/127.0",
        brands: "\"Firefox\";v=\"127\", \"Not)A;Brand\";v=\"99\"",
        platform: "\"macOS\"",
        mobile: "?0",
        weight: 0.05,
    },
    // ── Safari Desktop ───────────────────────────────────────────
    UaProfile {
        ua: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Safari/605.1.15",
        brands: "\"Safari\";v=\"17.5\", \"Not)A;Brand\";v=\"99\"",
        platform: "\"macOS\"",
        mobile: "?0",
        weight: 0.07,
    },
    // ── Mobile (small weight — keep desktop-dominant) ─────────────
    UaProfile {
        ua: "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1",
        brands: "\"Safari\";v=\"17.5\", \"Not)A;Brand\";v=\"99\"",
        platform: "\"iOS\"",
        mobile: "?1",
        weight: 0.04,
    },
    UaProfile {
        ua: "Mozilla/5.0 (Linux; Android 14; Pixel 8 Pro) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.6478.50 Mobile Safari/537.36",
        brands: "\"Not/A)Brand\";v=\"99\", \"Google Chrome\";v=\"126\", \"Chromium\";v=\"126\"",
        platform: "\"Android\"",
        mobile: "?1",
        weight: 0.04,
    },
];

/// Pick a weighted-random UA profile.
fn pick_ua_profile() -> &'static UaProfile {
    let total: f64 = UA_PROFILES.iter().map(|p| p.weight).sum();
    let mut rng = rand::thread_rng();
    let mut roll: f64 = rng.r#gen();
    roll *= total;
    let mut accum = 0.0;
    for p in UA_PROFILES {
        accum += p.weight;
        if roll <= accum {
            return p;
        }
    }
    // Fallback (should not reach due to floating-point, but just in case)
    &UA_PROFILES[0]
}

// ─────────────────────────────────────────────────────────────────────
// Per-domain rate limiter — enforces a random delay between requests
// to the same domain, mimicking human browsing cadence.
// ─────────────────────────────────────────────────────────────────────

#[derive(Clone)]
struct DomainRateLimiter {
    last_access: Arc<Mutex<HashMap<String, Instant>>>,
    min_delay: Duration,
    max_delay: Duration,
}

impl DomainRateLimiter {
    fn new(min_s: f64, max_s: f64) -> Self {
        Self {
            last_access: Arc::new(Mutex::new(HashMap::new())),
            min_delay: Duration::from_secs_f64(min_s),
            max_delay: Duration::from_secs_f64(max_s),
        }
    }

    /// Extracts the host from a URL string.
    fn extract_host(url_str: &str) -> Result<String> {
        let parsed = url::Url::parse(url_str)?;
        Ok(parsed.host_str().unwrap_or("unknown").to_string())
    }

    /// Waits if needed to satisfy the per-domain rate limit, atomically reserving
    /// the next allowed slot to prevent concurrent same-domain TOCTOU bursts.
    async fn wait(&self, url_str: &str) -> Option<Duration> {
        let host = Self::extract_host(url_str).ok()?;

        let required_delay = {
            let mut map = self.last_access.lock().unwrap();
            let now = Instant::now();
            if map.len() > 256 {
                map.retain(|_, ts| now.saturating_duration_since(*ts) < Duration::from_secs(60));
            }
            if let Some(last) = map.get(&host).copied() {
                let required = self.random_delay();
                let next_allowed = last + required;
                if next_allowed > now {
                    let wait = next_allowed - now;
                    map.insert(host, next_allowed);
                    Some(wait)
                } else {
                    map.insert(host, now);
                    None
                }
            } else {
                map.insert(host, now);
                None
            }
        };

        if let Some(d) = required_delay {
            tokio::time::sleep(d).await;
        }

        required_delay
    }

    /// Generate a random delay between min_delay and max_delay.
    fn random_delay(&self) -> Duration {
        let mut rng = rand::thread_rng();
        Duration::from_secs_f64(
            rng.gen_range(self.min_delay.as_secs_f64()..self.max_delay.as_secs_f64()),
        )
    }
}

// ─────────────────────────────────────────────────────────────────────
// SSRF protection — block loopback, private RFC1918, link-local/IMDS,
// CGNAT, ULA IPv6, and non-HTTP(S) schemes on both initial URLs and
// every redirect hop.
// ─────────────────────────────────────────────────────────────────────

fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || is_cgnat
                || is_benchmark
                || octets[0] == 0
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(mapped));
            }
            let segs = v6.segments();
            let is_ula = (segs[0] & 0xfe00) == 0xfc00;
            let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_ula
                || is_link_local
        }
    }
}

fn validate_url_host_static(parsed: &url::Url) -> Result<(String, u16)> {
    match parsed.scheme() {
        "http" | "https" => {}
        other => anyhow::bail!("Blocked URL scheme '{other}': only http:// and https:// are allowed"),
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("URL has no host"))?;
    let host_lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host_lower.is_empty()
        || host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower == "metadata.google.internal"
        || host_lower == "metadata"
    {
        anyhow::bail!("SSRF blocked: access to local/internal host '{host}' is not allowed");
    }
    let unbracketed = host_lower
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&host_lower);
    if let Ok(ip) = unbracketed.parse::<IpAddr>()
        && is_disallowed_ip(ip)
    {
        anyhow::bail!("SSRF blocked: access to private/loopback/link-local IP '{ip}' is not allowed");
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    Ok((unbracketed.to_string(), port))
}

async fn validate_url_ssrf(url_str: &str) -> Result<()> {
    let parsed = url::Url::parse(url_str).with_context(|| format!("invalid URL: {url_str}"))?;
    let (host, port) = validate_url_host_static(&parsed)?;
    if host.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    // Resolve DNS and block if ANY returned address is private/loopback/link-local.
    if let Ok(addrs) = tokio::net::lookup_host((host.as_str(), port)).await {
        for addr in addrs {
            if is_disallowed_ip(addr.ip()) {
                anyhow::bail!(
                    "SSRF blocked: host '{host}' resolved to private/internal address {}",
                    addr.ip()
                );
            }
        }
    }
    Ok(())
}

fn validate_redirect_target(url: &reqwest::Url) -> Result<()> {
    let (host, port) = validate_url_host_static(url)?;
    if host.parse::<IpAddr>().is_ok() {
        return Ok(());
    }
    use std::net::ToSocketAddrs;
    if let Ok(addrs) = (host.as_str(), port).to_socket_addrs() {
        for addr in addrs {
            if is_disallowed_ip(addr.ip()) {
                anyhow::bail!(
                    "SSRF blocked: redirect host '{host}' resolved to private/internal address {}",
                    addr.ip()
                );
            }
        }
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────
// WebFetchTool — persistent HTTP/2 client (stateless: no cross-session
// cookie jar) + SSRF redirect validation + robots.txt TTL cache + rate
// limiter + off-thread HTML/Markdown extraction.
// ─────────────────────────────────────────────────────────────────────

static SHARED_WEBFETCH_STATE: OnceLock<(reqwest::Client, RobotsCache, DomainRateLimiter)> =
    OnceLock::new();

fn shared_webfetch_state() -> &'static (reqwest::Client, RobotsCache, DomainRateLimiter) {
    SHARED_WEBFETCH_STATE.get_or_init(|| {
        let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 8 {
                return attempt.error("too many redirects");
            }
            if let Err(err) = validate_redirect_target(attempt.url()) {
                return attempt.error(err);
            }
            attempt.follow()
        });
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(90))
            .gzip(true)
            .brotli(true)
            .redirect(redirect_policy)
            .build()
            .expect("failed to build shared webfetch HTTP client");
        (
            client,
            RobotsCache::new(),
            DomainRateLimiter::new(2.0, 5.0),
        )
    })
}

pub struct WebFetchTool {
    client: reqwest::Client,
    robots_cache: RobotsCache,
    rate_limiter: DomainRateLimiter,
}

impl WebFetchTool {
    pub fn new() -> Self {
        let (client, robots_cache, rate_limiter) = shared_webfetch_state();
        Self {
            client: client.clone(),
            robots_cache: robots_cache.clone(),
            rate_limiter: rate_limiter.clone(),
        }
    }
}

impl Default for WebFetchTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &str {
        "webfetch"
    }

    fn description(&self) -> &str {
        "Fetch and extract readable content from a web page. \
Returns clean Markdown text with navigation, ads, and scripts removed. \
Use when you need to retrieve and analyze web content."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The URL to fetch content from (must be fully-formed and valid)"
                },
                "timeout": {
                    "type": "number",
                    "description": "Optional timeout in seconds (max 120). Defaults to 30.",
                    "default": 30
                }
            },
            "required": ["url"]
        })
    }

    fn has_static_schema(&self) -> bool {
        true
    }

    async fn execute(&self, args: Value) -> Result<String> {
        let url = args["url"]
            .as_str()
            .context("missing required parameter 'url'")?;

        let timeout_secs = args["timeout"].as_f64().unwrap_or(30.0).clamp(1.0, 120.0);
        let url_to_fetch = upgrade_to_https(url);

        // ── SSRF boundary guard (initial URL + DNS check) ───────────
        validate_url_ssrf(&url_to_fetch).await?;

        // ── Rate limiting ───────────────────────────────────────────
        let rate_delay = self.rate_limiter.wait(url).await;

        // ── Pick a weighted random UA + Client Hints ────────────────
        let profile = pick_ua_profile();

        // ── Build per-request browser-like headers (reusing shared TLS/HTTP2 pool) ─
        let mut headers = build_browser_headers(profile, &url_to_fetch);
        if let Ok(ua_val) = reqwest::header::HeaderValue::from_str(profile.ua) {
            headers.insert(reqwest::header::USER_AGENT, ua_val);
        }

        // ── Robots.txt check (cached per-origin for 10 minutes) ─────
        if let Ok(parsed_url) = url::Url::parse(&url_to_fetch) {
            check_robots_cached(&self.client, &self.robots_cache, &parsed_url, &url_to_fetch)
                .await?;
        }

        // ── Fetch with redirect chain tracking ──────────────────────
        let mut response = match self
            .client
            .get(&url_to_fetch)
            .headers(headers)
            .timeout(std::time::Duration::from_secs_f64(timeout_secs))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return Ok(format_http_error(&url_to_fetch, rate_delay, &e)),
        };

        let status_code = response.status().as_u16();
        let final_url = response.url().to_string();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("unknown")
            .to_string();

        if !response.status().is_success() {
            return Ok(format_http_status(
                url,
                &url_to_fetch,
                &final_url,
                status_code,
                &response,
            ));
        }

        // Reject image responses BEFORE downloading the body.
        if is_image_content_type(&content_type) {
            return Ok(format!(
                "Fetched URL: {final_url}\nContent-Type: {content_type}\nStatus: {status_code}\n\n\
                 The URL points to an image file. I cannot process or display images. \
                 Try fetching a web page (HTML) instead, or find the information in text form."
            ));
        }

        // Stream response body with a hard byte cap so huge pages never blow memory.
        let cap_hint = response
            .content_length()
            .map(|l| (l as usize).min(MAX_RESPONSE_BYTES))
            .unwrap_or(64 * 1024);
        let mut bytes = Vec::with_capacity(cap_hint);
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let remaining = MAX_RESPONSE_BYTES.saturating_sub(bytes.len());
                    if remaining == 0 {
                        break;
                    }
                    let take = chunk.len().min(remaining);
                    bytes.extend_from_slice(&chunk[..take]);
                    if bytes.len() >= MAX_RESPONSE_BYTES {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    return Ok(format!(
                        "Failed to read response body from {final_url}: {e}\n\n\
                         The request succeeded (status {status_code}) but the response body \
                         could not be retrieved."
                    ));
                }
            }
        }

        // ── Offload CPU-heavy decompression + Readability + htmd off Tokio workers ─
        // Wrapped in catch_unwind inside the blocking thread so parser bugs on
        // malformed HTML can never crash or stall async worker threads.
        let final_url_for_extract = final_url.clone();
        let extraction = tokio::task::spawn_blocking(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let body = if bytes.starts_with(&[0x1f, 0x8b]) {
                    use std::io::Read;
                    let mut decoder = flate2::read::GzDecoder::new(&bytes[..]);
                    let mut decoded = Vec::new();
                    let mut limited = decoder.by_ref().take(MAX_RESPONSE_BYTES as u64);
                    if limited.read_to_end(&mut decoded).is_ok() {
                        String::from_utf8_lossy(&decoded).into_owned()
                    } else {
                        String::from_utf8_lossy(&bytes).into_owned()
                    }
                } else {
                    match String::from_utf8(bytes) {
                        Ok(s) => s,
                        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
                    }
                };
                let meta = extract_meta(&body);
                let readable = extract_readable(&body, &final_url_for_extract);
                (meta, readable)
            }))
        })
        .await;

        let (meta, extracted) = match extraction {
            Ok(Ok(pair)) => pair,
            _ => {
                tracing::error!(url = %final_url, "webfetch: content extraction panicked");
                return Ok(format!(
                    "Fetched: {final_url}\nStatus: {status_code}\n\n\
                     Content extraction failed unexpectedly. The page was retrieved but could not be parsed."
                ));
            }
        };

        // ── Truncation ──────────────────────────────────────────────
        let max_len = 80_000;
        let truncated = if extracted.len() > max_len {
            let head = crate::util::utf8_prefix(&extracted, max_len);
            format!(
                "{head}...\n\n[Content truncated at {max_len} chars. \
                 Total: {} chars. Consider using a more specific URL.]",
                extracted.chars().count()
            )
        } else {
            extracted
        };

        let mut output = String::new();

        // ── Meta info header ────────────────────────────────────────
        if !meta.is_empty() {
            output.push_str(&meta);
            output.push_str("\n");
        }

        // ── Redirect info ───────────────────────────────────────────
        if url_to_fetch != final_url {
            output.push_str(&format!("Redirected: {url_to_fetch} → {final_url}\n\n"));
        }

        output.push_str(&format!(
            "Fetched: {final_url}\nStatus: {status_code}\n\n{truncated}",
        ));

        Ok(output)
    }
}

// ─────────────────────────────────────────────────────────────────────
// Submodules html and error hold browser emulation, robots check, and error formatting.
// ─────────────────────────────────────────────────────────────────────
