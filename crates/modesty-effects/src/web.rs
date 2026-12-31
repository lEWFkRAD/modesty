//! Multi-provider web search cascade and SSRF-hardened readability web fetch.

use crate::ssrf::{
    shared_local_searxng_client, shared_ssrf_client, shared_ssrf_client_no_redirect,
    validate_public_url, MAX_FETCH_REDIRECTS,
};
use crate::web_cache::{WebCache, WEB_CACHE_TTL_SECS};
use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

// ---------------------------------------------------------------------------
// Web tools (multi-provider search cascade + hardened readability web_fetch)
// ---------------------------------------------------------------------------

const MAX_FETCH_BYTES: usize = 4 * 1024 * 1024;
const MAX_EXTRACT_CHARS: usize = 16_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchApiKeys {
    #[serde(default)]
    pub searxng_url: Option<String>,
    #[serde(default)]
    pub brave: Option<String>,
    #[serde(default)]
    pub tavily: Option<String>,
    #[serde(default)]
    pub exa: Option<String>,
}

impl SearchApiKeys {
    fn non_empty(v: Option<&str>) -> Option<String> {
        v.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    }

    pub(crate) fn effective_searxng_url(&self) -> Option<String> {
        let raw = Self::non_empty(self.searxng_url.as_deref())
            .or_else(|| {
                std::env::var("MODESTY_SEARXNG_URL")
                    .ok()
                    .and_then(|s| Self::non_empty(Some(&s)))
            })
            .unwrap_or_else(|| "http://127.0.0.1:8888".to_string());
        let lower = raw.to_ascii_lowercase();
        if lower == "off" || lower == "disabled" || lower == "none" {
            None
        } else {
            Some(raw)
        }
    }

    /// Nobody chose a SearXNG address: the usual one on this computer is only worth a look.
    fn searxng_is_a_guess(&self) -> bool {
        Self::non_empty(self.searxng_url.as_deref()).is_none()
            && std::env::var("MODESTY_SEARXNG_URL")
                .ok()
                .and_then(|s| Self::non_empty(Some(&s)))
                .is_none()
    }

    /// The search services with a key, or an address of their own, by the names people know.
    pub fn sources(&self) -> Vec<&'static str> {
        [
            (
                !self.searxng_is_a_guess() && self.effective_searxng_url().is_some(),
                "SearXNG",
            ),
            (self.effective_brave().is_some(), "Brave"),
            (self.effective_tavily().is_some(), "Tavily"),
            (self.effective_exa().is_some(), "Exa"),
        ]
        .into_iter()
        .filter_map(|(set, name)| set.then_some(name))
        .collect()
    }

    fn effective_brave(&self) -> Option<String> {
        Self::non_empty(self.brave.as_deref()).or_else(|| {
            std::env::var("BRAVE_API_KEY")
                .ok()
                .and_then(|s| Self::non_empty(Some(&s)))
        })
    }

    fn effective_tavily(&self) -> Option<String> {
        Self::non_empty(self.tavily.as_deref()).or_else(|| {
            std::env::var("TAVILY_API_KEY")
                .ok()
                .and_then(|s| Self::non_empty(Some(&s)))
        })
    }

    fn effective_exa(&self) -> Option<String> {
        Self::non_empty(self.exa.as_deref()).or_else(|| {
            std::env::var("EXA_API_KEY")
                .ok()
                .and_then(|s| Self::non_empty(Some(&s)))
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebSearchHit {
    pub title: String,
    pub url: String,
    pub domain: String,
    pub snippet: String,
    pub published: Option<String>,
}

const MAX_SEARCH_BODY_BYTES: usize = 2 * 1024 * 1024;

async fn read_bounded_text(mut resp: reqwest::Response, max_bytes: usize) -> Result<String> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.context("read HTTP body chunk")? {
        let rem = max_bytes.saturating_sub(buf.len());
        if rem == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..chunk.len().min(rem)]);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

pub(crate) fn html_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        let bound = after.floor_char_boundary(after.len().min(12));
        if let Some(semi) = after[..bound].find(';') {
            let entity = &after[1..semi];
            let decoded: Option<char> = if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = entity.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    "ndash" => Some('–'),
                    "mdash" => Some('—'),
                    "hellip" => Some('…'),
                    "lsquo" => Some('‘'),
                    "rsquo" => Some('’'),
                    "ldquo" => Some('“'),
                    "rdquo" => Some('”'),
                    _ => None,
                }
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &after[1..];
    }
    out.push_str(rest);
    out
}

fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ => {
                if !in_tag {
                    out.push(c);
                }
            }
        }
    }
    html_unescape(&out)
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_domain(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches("www.").to_ascii_lowercase())
        })
        .unwrap_or_default()
}

pub(crate) fn normalize_recency(recency: Option<&str>) -> Option<&'static str> {
    let r = recency?.trim().to_ascii_lowercase();
    match r.as_str() {
        "day" | "d" | "24h" | "1d" | "pd" => Some("day"),
        "week" | "w" | "7d" | "1w" | "pw" => Some("week"),
        "month" | "m" | "30d" | "1m" | "pm" => Some("month"),
        "year" | "y" | "365d" | "1y" | "py" => Some("year"),
        _ => None,
    }
}

fn query_with_domain(query: &str, domain: Option<&str>) -> String {
    match domain.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) if !query.to_ascii_lowercase().contains("site:") => {
            format!("site:{} {}", d, query.trim())
        }
        _ => query.trim().to_string(),
    }
}

pub fn format_search_results(query: &str, provider: &str, hits: &[WebSearchHit]) -> String {
    let mut out = format!(
        "Web search for \"{}\" ({} results, via {}):\n",
        query,
        hits.len(),
        provider
    );
    for (i, hit) in hits.iter().enumerate() {
        out.push_str(&format!(
            "\n{}. {}\n   URL: {}\n",
            i + 1,
            hit.title,
            hit.url
        ));
        let mut meta_parts: Vec<String> = Vec::new();
        if !hit.domain.is_empty() {
            meta_parts.push(format!("Domain: {}", hit.domain));
        }
        if let Some(pub_str) = hit.published.as_deref().filter(|p| !p.trim().is_empty()) {
            meta_parts.push(format!("Published: {}", pub_str.trim()));
        }
        if !meta_parts.is_empty() {
            out.push_str(&format!("   {}\n", meta_parts.join(" | ")));
        }
        if !hit.snippet.is_empty() {
            out.push_str(&format!("   {}\n", hit.snippet));
        }
    }
    out.push_str("\nUse web_fetch on a result URL to read the full page.");
    out
}

pub fn parse_searxng_json(raw: &str, limit: usize) -> Result<Vec<WebSearchHit>> {
    let v: serde_json::Value =
        serde_json::from_str(raw).context("parsing SearXNG JSON response")?;
    let arr = v
        .get("results")
        .and_then(|r| r.as_array())
        .ok_or_else(|| anyhow!("SearXNG JSON missing 'results' array"))?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut hits: Vec<WebSearchHit> = Vec::new();
    for item in arr {
        if hits.len() >= limit {
            break;
        }
        let url = item
            .get("url")
            .and_then(|u| u.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let title = collapse_ws(&strip_tags(
            item.get("title").and_then(|t| t.as_str()).unwrap_or(""),
        ));
        if url.is_empty() || title.is_empty() || !seen.insert(url.clone()) {
            continue;
        }
        let snippet_raw = item
            .get("content")
            .or_else(|| item.get("snippet"))
            .and_then(|s| s.as_str())
            .unwrap_or("");
        let snippet = collapse_ws(&strip_tags(snippet_raw));
        let published = item
            .get("publishedDate")
            .or_else(|| item.get("pubdate"))
            .and_then(|p| p.as_str())
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(ToString::to_string);
        let domain = extract_domain(&url);
        hits.push(WebSearchHit {
            title,
            url,
            domain,
            snippet,
            published,
        });
    }
    Ok(hits)
}

pub(crate) async fn search_searxng(
    base_url: &str,
    query: &str,
    limit: usize,
    domain: Option<&str>,
    recency: Option<&str>,
) -> Result<Vec<WebSearchHit>> {
    let parsed_base = reqwest::Url::parse(base_url.trim())
        .with_context(|| format!("invalid SearXNG URL: {}", base_url))?;
    match parsed_base.scheme() {
        "http" | "https" => {}
        s => return Err(anyhow!("unsupported SearXNG scheme '{}'", s)),
    }
    let host = parsed_base
        .host_str()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    let is_loopback = host == "127.0.0.1" || host == "localhost" || host == "::1";
    let client = if is_loopback {
        shared_local_searxng_client()?
    } else {
        validate_public_url(base_url).await?;
        shared_ssrf_client_no_redirect()?
    };
    let eff_query = query_with_domain(query, domain);
    let mut url = format!(
        "{}/search?q={}&format=json",
        base_url.trim().trim_end_matches('/'),
        pct_encode(&eff_query)
    );
    if let Some(tr) = normalize_recency(recency) {
        url.push_str(&format!("&time_range={}", tr));
    }
    let resp = client
        .get(&url)
        .timeout(Duration::from_secs(SEARXNG_TIMEOUT_SECS))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .context("SearXNG request failed")?;
    if !resp.status().is_success() {
        return Err(anyhow!("SearXNG returned HTTP {}", resp.status()));
    }
    let body = read_bounded_text(resp, MAX_SEARCH_BODY_BYTES).await?;
    parse_searxng_json(&body, limit)
}

async fn search_brave(
    api_key: &str,
    query: &str,
    limit: usize,
    domain: Option<&str>,
    recency: Option<&str>,
) -> Result<Vec<WebSearchHit>> {
    let eff_query = query_with_domain(query, domain);
    let mut url = format!(
        "https://api.search.brave.com/res/v1/web/search?q={}&count={}",
        pct_encode(&eff_query),
        limit.clamp(1, 20)
    );
    if let Some(tr) = normalize_recency(recency) {
        let freshness = match tr {
            "day" => "pd",
            "week" => "pw",
            "month" => "pm",
            "year" => "py",
            _ => "",
        };
        if !freshness.is_empty() {
            url.push_str(&format!("&freshness={}", freshness));
        }
    }
    // Use no-redirect SSRF client so X-Subscription-Token cannot leak across redirects.
    let client = shared_ssrf_client_no_redirect()?;
    let resp = client
        .get(&url)
        .timeout(Duration::from_secs(12))
        .header(reqwest::header::ACCEPT, "application/json")
        .header("X-Subscription-Token", api_key)
        .send()
        .await
        .context("Brave Search request failed")?;
    if !resp.status().is_success() {
        return Err(ServiceRefusal::error("Brave Search", resp.status()));
    }
    let body = read_bounded_text(resp, MAX_SEARCH_BODY_BYTES).await?;
    let v: serde_json::Value = serde_json::from_str(&body).context("parse Brave Search JSON")?;
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    if let Some(arr) = v
        .get("web")
        .and_then(|w| w.get("results"))
        .and_then(|r| r.as_array())
    {
        for item in arr {
            if hits.len() >= limit {
                break;
            }
            let link = item
                .get("url")
                .and_then(|u| u.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let title = collapse_ws(&strip_tags(
                item.get("title").and_then(|t| t.as_str()).unwrap_or(""),
            ));
            if link.is_empty() || title.is_empty() || !seen.insert(link.clone()) {
                continue;
            }
            let snippet = collapse_ws(&strip_tags(
                item.get("description")
                    .and_then(|d| d.as_str())
                    .unwrap_or(""),
            ));
            let published = item
                .get("page_age")
                .or_else(|| item.get("age"))
                .and_then(|a| a.as_str())
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(ToString::to_string);
            let domain = extract_domain(&link);
            hits.push(WebSearchHit {
                title,
                url: link,
                domain,
                snippet,
                published,
            });
        }
    }
    Ok(hits)
}

async fn search_tavily(
    api_key: &str,
    query: &str,
    limit: usize,
    domain: Option<&str>,
    recency: Option<&str>,
) -> Result<Vec<WebSearchHit>> {
    let mut payload = serde_json::json!({
        "api_key": api_key,
        "query": query.trim(),
        "max_results": limit.clamp(1, 10),
        "search_depth": "basic"
    });
    if let Some(d) = domain.map(str::trim).filter(|d| !d.is_empty()) {
        payload["include_domains"] = serde_json::json!([d]);
    }
    if let Some(tr) = normalize_recency(recency) {
        let days: u32 = match tr {
            "day" => 1,
            "week" => 7,
            "month" => 30,
            "year" => 365,
            _ => 30,
        };
        payload["days"] = serde_json::json!(days);
    }
    let client = shared_ssrf_client_no_redirect()?;
    let resp = client
        .post("https://api.tavily.com/search")
        .timeout(Duration::from_secs(12))
        .json(&payload)
        .send()
        .await
        .context("Tavily Search request failed")?;
    if !resp.status().is_success() {
        return Err(ServiceRefusal::error("Tavily Search", resp.status()));
    }
    let body = read_bounded_text(resp, MAX_SEARCH_BODY_BYTES).await?;
    let v: serde_json::Value = serde_json::from_str(&body).context("parse Tavily JSON")?;
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    if let Some(arr) = v.get("results").and_then(|r| r.as_array()) {
        for item in arr {
            if hits.len() >= limit {
                break;
            }
            let link = item
                .get("url")
                .and_then(|u| u.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let title = collapse_ws(&strip_tags(
                item.get("title").and_then(|t| t.as_str()).unwrap_or(""),
            ));
            if link.is_empty() || title.is_empty() || !seen.insert(link.clone()) {
                continue;
            }
            let snippet = collapse_ws(&strip_tags(
                item.get("content").and_then(|c| c.as_str()).unwrap_or(""),
            ));
            let published = item
                .get("published_date")
                .and_then(|p| p.as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(ToString::to_string);
            let domain = extract_domain(&link);
            hits.push(WebSearchHit {
                title,
                url: link,
                domain,
                snippet,
                published,
            });
        }
    }
    Ok(hits)
}

async fn search_exa(
    api_key: &str,
    query: &str,
    limit: usize,
    domain: Option<&str>,
    recency: Option<&str>,
) -> Result<Vec<WebSearchHit>> {
    let mut payload = serde_json::json!({
        "query": query.trim(),
        "numResults": limit.clamp(1, 10),
        "contents": { "highlights": true }
    });
    if let Some(d) = domain.map(str::trim).filter(|d| !d.is_empty()) {
        payload["includeDomains"] = serde_json::json!([d]);
    }
    if let Some(tr) = normalize_recency(recency) {
        let days: i64 = match tr {
            "day" => 1,
            "week" => 7,
            "month" => 30,
            "year" => 365,
            _ => 30,
        };
        let since = (Utc::now() - chrono::Duration::days(days)).to_rfc3339();
        payload["startPublishedDate"] = serde_json::json!(since);
    }
    // Use no-redirect SSRF client so x-api-key cannot leak across redirects.
    let client = shared_ssrf_client_no_redirect()?;
    let resp = client
        .post("https://api.exa.ai/search")
        .timeout(Duration::from_secs(12))
        .header("x-api-key", api_key)
        .json(&payload)
        .send()
        .await
        .context("Exa Search request failed")?;
    if !resp.status().is_success() {
        return Err(ServiceRefusal::error("Exa Search", resp.status()));
    }
    let body = read_bounded_text(resp, MAX_SEARCH_BODY_BYTES).await?;
    let v: serde_json::Value = serde_json::from_str(&body).context("parse Exa JSON")?;
    let mut hits = Vec::new();
    let mut seen = HashSet::new();
    if let Some(arr) = v.get("results").and_then(|r| r.as_array()) {
        for item in arr {
            if hits.len() >= limit {
                break;
            }
            let link = item
                .get("url")
                .and_then(|u| u.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let title = collapse_ws(&strip_tags(
                item.get("title").and_then(|t| t.as_str()).unwrap_or(""),
            ));
            if link.is_empty() || title.is_empty() || !seen.insert(link.clone()) {
                continue;
            }
            let snippet_raw = item
                .get("highlights")
                .and_then(|h| h.as_array())
                .and_then(|a| a.first())
                .and_then(|s| s.as_str())
                .or_else(|| item.get("text").and_then(|t| t.as_str()))
                .unwrap_or("");
            let snippet_full = collapse_ws(&strip_tags(snippet_raw));
            let snippet: String = snippet_full.chars().take(360).collect();
            let published = item
                .get("publishedDate")
                .and_then(|p| p.as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(ToString::to_string);
            let domain = extract_domain(&link);
            hits.push(WebSearchHit {
                title,
                url: link,
                domain,
                snippet,
                published,
            });
        }
    }
    Ok(hits)
}

pub(crate) fn parse_ddg_html(html: &str, limit: usize) -> Vec<WebSearchHit> {
    let mut results: Vec<WebSearchHit> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut rest = html;
    while results.len() < limit {
        let Some(pos) = rest.find("result__a") else {
            break;
        };
        let seg = &rest[pos..];
        let Some(hs) = seg.find("href=\"") else {
            break;
        };
        let seg = &seg[hs + 6..];
        let Some(he) = seg.find('"') else {
            break;
        };
        let href = html_unescape(&seg[..he]);
        let Some(gt) = seg.find('>') else {
            break;
        };
        let after = &seg[gt + 1..];
        let title_end = after
            .find("</a>")
            .unwrap_or_else(|| after.floor_char_boundary(after.len().min(300)));
        let title = collapse_ws(&strip_tags(&after[..title_end]));
        let mut real = href
            .split("uddg=")
            .nth(1)
            .map(|t| pct_decode(t.split('&').next().unwrap_or("")))
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| href.clone());
        if real.starts_with("//") {
            real = format!("https:{}", real);
        }
        let next_result = after.find("result__a").unwrap_or(after.len());
        let block = &after[..next_result];
        let snippet = match block.find("result__snippet") {
            Some(sp) => {
                let sseg = &block[sp..];
                match sseg.find('>') {
                    Some(sgt) => {
                        let stext = &sseg[sgt + 1..];
                        let send = stext
                            .find("</a>")
                            .or_else(|| stext.find("</div>"))
                            .or_else(|| stext.find("</td>"))
                            .unwrap_or_else(|| stext.floor_char_boundary(stext.len().min(500)));
                        collapse_ws(&strip_tags(&stext[..send]))
                    }
                    None => String::new(),
                }
            }
            None => String::new(),
        };
        if !title.is_empty() && !real.is_empty() && seen.insert(real.clone()) {
            let domain = extract_domain(&real);
            results.push(WebSearchHit {
                title,
                url: real,
                domain,
                snippet,
                published: None,
            });
        }
        rest = after;
    }
    results
}

async fn search_ddg_html(
    query: &str,
    limit: usize,
    domain: Option<&str>,
    recency: Option<&str>,
) -> Result<Vec<WebSearchHit>> {
    let eff_query = query_with_domain(query, domain);
    let mut url = format!(
        "https://html.duckduckgo.com/html/?q={}",
        pct_encode(&eff_query)
    );
    if let Some(tr) = normalize_recency(recency) {
        let df = match tr {
            "day" => "d",
            "week" => "w",
            "month" => "m",
            "year" => "y",
            _ => "",
        };
        if !df.is_empty() {
            url.push_str(&format!("&df={}", df));
        }
    }
    let client = shared_ssrf_client()?;
    let mut resp = client
        .get(&url)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .context("DuckDuckGo search request failed")?;
    if !resp.status().is_success() {
        return Err(anyhow!("DuckDuckGo returned HTTP {}", resp.status()));
    }
    let status = resp.status();
    const MAX_DDG_BYTES: usize = 2 * 1024 * 1024;
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.context("read DuckDuckGo response")? {
        if buf.len().saturating_add(chunk.len()) > MAX_DDG_BYTES {
            let take = MAX_DDG_BYTES.saturating_sub(buf.len());
            buf.extend_from_slice(&chunk[..take]);
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    let html = String::from_utf8_lossy(&buf);
    if is_robot_check(status, &html) {
        return Err(anyhow!(
            "DuckDuckGo wants to see a person and gave no results"
        ));
    }
    Ok(parse_ddg_html(&html, limit))
}

/// DuckDuckGo often answers a program with a picture puzzle for people. That page counts as a
/// success by its number (202) and holds no results, so without this it looks like "nothing found".
pub(crate) fn is_robot_check(status: reqwest::StatusCode, html: &str) -> bool {
    status == reqwest::StatusCode::ACCEPTED || html.contains("anomaly-modal")
}

/// A search service answered, but not with results.
#[derive(Debug)]
struct ServiceRefusal {
    service: &'static str,
    status: reqwest::StatusCode,
}

impl ServiceRefusal {
    fn error(service: &'static str, status: reqwest::StatusCode) -> anyhow::Error {
        anyhow::Error::new(Self { service, status })
    }
}

impl std::fmt::Display for ServiceRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} returned HTTP {}", self.service, self.status)
    }
}

impl std::error::Error for ServiceRefusal {}

/// Why a key for a search service was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKeyProblem {
    /// Modesty has no such service.
    UnknownService,
    /// The service does not know the key.
    Refused,
    /// The key is good, but its searches are used up for now.
    UsedUp,
    /// The service could not be reached, or it had trouble of its own.
    Unreachable,
}

pub(crate) fn key_problem(err: &anyhow::Error) -> SearchKeyProblem {
    match err
        .downcast_ref::<ServiceRefusal>()
        .map(|r| r.status.as_u16())
    {
        // Brave answers 422 to a key that does not have the right form.
        Some(400 | 401 | 403 | 422) => SearchKeyProblem::Refused,
        // Tavily has numbers of its own for a used-up plan: 432 and 433.
        Some(402 | 429 | 432 | 433) => SearchKeyProblem::UsedUp,
        _ => SearchKeyProblem::Unreachable,
    }
}

/// A question that every search service can answer and that says nothing about the user.
const TRIAL_QUERY: &str = "wikipedia";

/// Tries a key with one real search, before it is stored.
pub async fn try_search_key(service: &str, key: &str) -> std::result::Result<(), SearchKeyProblem> {
    let tried = match service {
        "brave" => search_brave(key, TRIAL_QUERY, 1, None, None).await,
        "tavily" => search_tavily(key, TRIAL_QUERY, 1, None, None).await,
        "exa" => search_exa(key, TRIAL_QUERY, 1, None, None).await,
        _ => return Err(SearchKeyProblem::UnknownService),
    };
    tried.map(|_| ()).map_err(|e| key_problem(&e))
}

/// Who answers a search on this computer right now, or what each service said instead.
pub async fn try_search(keys: &SearchApiKeys) -> std::result::Result<&'static str, Vec<String>> {
    match web_search_single_pass(TRIAL_QUERY, 1, None, None, keys).await {
        (Some((_, provider)), _) => Ok(provider),
        (None, errors) => Err(errors),
    }
}

/// Strip strict search operators (quotes, boolean `OR`/`AND`, parentheses, `site:`/`intitle:`
/// prefixes) to build a broader fallback query when an exact query yields 0 hits.
pub(crate) fn relax_search_query(query: &str) -> Option<String> {
    let mut cleaned_tokens: Vec<String> = Vec::new();
    for raw in query.split_whitespace() {
        let stripped = raw.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | ','));
        if stripped.is_empty() {
            continue;
        }
        if matches!(stripped, "OR" | "AND" | "NOT") {
            continue;
        }
        if let Some(rest) = stripped
            .strip_prefix("site:")
            .or_else(|| stripped.strip_prefix("inurl:"))
            .or_else(|| stripped.strip_prefix("intitle:"))
        {
            // Keep domain name without the strict `site:` operator only if non-empty
            let dom = rest.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')'));
            if !dom.is_empty() {
                if let Some(brand) = dom
                    .split('.')
                    .next()
                    .filter(|b| b.len() >= 3 && *b != "www")
                {
                    cleaned_tokens.push(brand.to_string());
                }
            }
            continue;
        }
        if stripped.starts_with('-') && stripped.len() > 1 {
            continue;
        }
        cleaned_tokens.push(stripped.to_string());
    }
    let relaxed = cleaned_tokens.join(" ");
    if relaxed.is_empty() || relaxed.eq_ignore_ascii_case(query.trim()) {
        None
    } else {
        Some(relaxed)
    }
}

const SEARXNG_TIMEOUT_SECS: u64 = 10;
pub(crate) const SEARXNG_RETRY_BACKOFF_MS: u64 = 600;
pub(crate) const MAX_CONCURRENT_WEB_SEARCHES: usize = 2;

/// Process-wide concurrency limiter for outbound `web_search` requests so parallel
/// tool waves (up to 8 calls/turn) smoothly pipeline instead of slamming SearXNG
/// and upstream engines simultaneously and tripping rate limits / CAPTCHAs.
pub(crate) fn shared_web_search_semaphore() -> &'static tokio::sync::Semaphore {
    static SEM: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    SEM.get_or_init(|| tokio::sync::Semaphore::new(MAX_CONCURRENT_WEB_SEARCHES))
}

pub(crate) fn is_retryable_searxng_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    !(msg.contains("invalid searxng url")
        || msg.contains("unsupported searxng scheme")
        || msg.contains("ssrf"))
}

fn nobody_there(err: &anyhow::Error) -> bool {
    err.chain()
        .filter_map(|e| e.downcast_ref::<reqwest::Error>())
        .any(reqwest::Error::is_connect)
}

/// Told to the model, which passes it on: without a key of its own, search depends on luck.
pub(crate) const SEARCH_NEEDS_A_KEY: &str = "Web search is not set up on this computer. Tell the \
     user: open Settings, Abilities, and add a free key for web search. Do not search again \
     until then; web_fetch still opens pages whose address you know.";

async fn web_search_single_pass(
    q: &str,
    n: usize,
    norm_dom: Option<&str>,
    norm_rec: Option<&str>,
    keys: &SearchApiKeys,
) -> (Option<(String, &'static str)>, Vec<String>) {
    let mut errors: Vec<String> = Vec::new();

    // 1. SearXNG JSON API (10s timeout + one brief retry on transient empty/timeout)
    if let Some(sx_url) = keys.effective_searxng_url() {
        let mut last_err: Option<String> = None;
        for attempt in 0..2 {
            match search_searxng(&sx_url, q, n, norm_dom, norm_rec).await {
                Ok(hits) if !hits.is_empty() => {
                    return (
                        Some((format_search_results(q, "SearXNG", &hits), "SearXNG")),
                        errors,
                    );
                }
                Ok(_) => {
                    last_err = Some("SearXNG: 0 results".to_string());
                }
                // Most computers have no SearXNG. That is no fault, and waiting won't bring one.
                Err(e) if keys.searxng_is_a_guess() && nobody_there(&e) => {
                    last_err = None;
                    break;
                }
                Err(e) => {
                    let retryable = is_retryable_searxng_error(&e);
                    last_err = Some(format!("SearXNG: {}", e));
                    if !retryable {
                        break;
                    }
                }
            }
            if attempt == 0 {
                tokio::time::sleep(Duration::from_millis(SEARXNG_RETRY_BACKOFF_MS)).await;
            }
        }
        if let Some(err) = last_err {
            errors.push(err);
        }
    }

    // 2. Brave Search API (if configured)
    if let Some(brave_key) = keys.effective_brave() {
        match search_brave(&brave_key, q, n, norm_dom, norm_rec).await {
            Ok(hits) if !hits.is_empty() => {
                return (
                    Some((format_search_results(q, "Brave", &hits), "Brave")),
                    errors,
                );
            }
            Ok(_) => errors.push("Brave: 0 results".to_string()),
            Err(e) => errors.push(format!("Brave: {}", e)),
        }
    }

    // 3. Tavily Search API (if configured)
    if let Some(tavily_key) = keys.effective_tavily() {
        match search_tavily(&tavily_key, q, n, norm_dom, norm_rec).await {
            Ok(hits) if !hits.is_empty() => {
                return (
                    Some((format_search_results(q, "Tavily", &hits), "Tavily")),
                    errors,
                );
            }
            Ok(_) => errors.push("Tavily: 0 results".to_string()),
            Err(e) => errors.push(format!("Tavily: {}", e)),
        }
    }

    // 4. Exa Search API (if configured)
    if let Some(exa_key) = keys.effective_exa() {
        match search_exa(&exa_key, q, n, norm_dom, norm_rec).await {
            Ok(hits) if !hits.is_empty() => {
                return (
                    Some((format_search_results(q, "Exa", &hits), "Exa")),
                    errors,
                );
            }
            Ok(_) => errors.push("Exa: 0 results".to_string()),
            Err(e) => errors.push(format!("Exa: {}", e)),
        }
    }

    // 5. DuckDuckGo HTML fallback
    match search_ddg_html(q, n, norm_dom, norm_rec).await {
        Ok(hits) if !hits.is_empty() => {
            return (
                Some((format_search_results(q, "DuckDuckGo", &hits), "DuckDuckGo")),
                errors,
            );
        }
        Ok(_) => errors.push("DuckDuckGo: 0 parseable results".to_string()),
        Err(e) => errors.push(format!("DuckDuckGo: {}", e)),
    }

    (None, errors)
}

pub(crate) async fn web_search_cascade(
    query: &str,
    count: u32,
    domain: Option<&str>,
    recency: Option<&str>,
    keys: &SearchApiKeys,
    cache: &WebCache,
) -> Result<String> {
    let q = query.trim();
    if q.is_empty() {
        return Err(anyhow!("web_search requires a non-empty query"));
    }
    let n = count.clamp(1, 10) as usize;
    let norm_dom = domain.map(str::trim).filter(|d| !d.is_empty());
    let norm_rec = normalize_recency(recency);
    let cache_key = format!(
        "search:v1:{}:{}:{}:{}",
        q.to_ascii_lowercase(),
        n,
        norm_dom.unwrap_or("").to_ascii_lowercase(),
        norm_rec.unwrap_or("")
    );
    if let Some(cached) = cache.get(&cache_key, WEB_CACHE_TTL_SECS) {
        return Ok(cached);
    }

    let _permit = shared_web_search_semaphore()
        .acquire()
        .await
        .map_err(|_| anyhow!("web_search concurrency limiter closed"))?;

    let (first_hit, mut errors) = web_search_single_pass(q, n, norm_dom, norm_rec, keys).await;
    if let Some((formatted, _provider)) = first_hit {
        let _ = cache.put(&cache_key, "search", &formatted);
        return Ok(formatted);
    }

    // Automatic relaxed-query retry when strict operators (quotes / OR / site:) yield 0 hits.
    if let Some(relaxed) = relax_search_query(q) {
        let (retry_hit, retry_errs) =
            web_search_single_pass(&relaxed, n, norm_dom, norm_rec, keys).await;
        if let Some((formatted, _provider)) = retry_hit {
            let annotated = format!(
                "[Note: exact query returned 0 hits; automatically broadened to `{relaxed}`]\n{formatted}"
            );
            let _ = cache.put(&cache_key, "search", &annotated);
            return Ok(annotated);
        }
        errors.extend(retry_errs);
    }

    if keys.sources().is_empty() {
        return Err(anyhow!("{SEARCH_NEEDS_A_KEY} ({})", errors.join("; ")));
    }
    Err(anyhow!(
        "all web_search providers returned no results ({})",
        errors.join("; ")
    ))
}

fn truncate_chars(s: &str, max_chars: usize) -> (String, bool) {
    let mut iter = s.char_indices();
    match iter.nth(max_chars) {
        Some((byte_idx, _)) => (s[..byte_idx].to_string(), true),
        None => (s.to_string(), false),
    }
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start_tag = lower.find("<title")?;
    let after_open = html[start_tag..].find('>')? + start_tag + 1;
    let end_rel = lower[after_open..].find("</title>")?;
    let title = collapse_ws(&strip_tags(&html[after_open..after_open + end_rel]));
    if title.is_empty() {
        None
    } else {
        Some(title)
    }
}

fn html_to_text(html: &str) -> String {
    const MAX_TAG_BUF: usize = 4096;
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    let mut tag_buf = String::new();
    let mut skip_close: Option<&'static str> = None;
    let mut chars = html.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(close) = skip_close {
            if c == '<' {
                let mut probe = String::with_capacity(close.len());
                let mut p = chars.clone();
                for _ in 0..close.len() {
                    match p.next() {
                        Some(nc) => probe.push(nc),
                        None => break,
                    }
                }
                if probe.eq_ignore_ascii_case(close) {
                    for nc in chars.by_ref() {
                        if nc == '>' {
                            break;
                        }
                    }
                    skip_close = None;
                }
            }
            continue;
        }
        match c {
            '<' => {
                in_tag = true;
                tag_buf.clear();
            }
            '>' => {
                in_tag = false;
                let t = tag_buf.trim();
                let self_closing = t.ends_with('/');
                let tag_name = t
                    .trim_end_matches('/')
                    .split(|ch: char| ch.is_ascii_whitespace() || ch == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !self_closing && tag_name == "script" {
                    skip_close = Some("/script");
                } else if !self_closing && tag_name == "style" {
                    skip_close = Some("/style");
                } else if !self_closing && tag_name == "noscript" {
                    skip_close = Some("/noscript");
                } else if matches!(
                    tag_name.as_str(),
                    "br" | "/p"
                        | "/div"
                        | "/li"
                        | "/tr"
                        | "/h1"
                        | "/h2"
                        | "/h3"
                        | "/h4"
                        | "/h5"
                        | "/h6"
                ) {
                    out.push('\n');
                } else {
                    out.push(' ');
                }
            }
            _ => {
                if in_tag {
                    if tag_buf.len() < MAX_TAG_BUF {
                        tag_buf.push(c);
                    }
                } else {
                    out.push(c);
                }
            }
        }
    }
    let text = html_unescape(&out);
    let mut lines: Vec<&str> = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() && lines.last().map(|p: &&str| p.is_empty()).unwrap_or(false) {
            continue;
        }
        lines.push(l);
    }
    lines.join("\n").trim().to_string()
}

fn find_web_extract_script() -> Option<PathBuf> {
    if let Ok(repo) = std::env::var("MODESTY_REPO_DIR") {
        let p = PathBuf::from(repo).join("scripts/web_extract.py");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let p = PathBuf::from(home).join("modesty/scripts/web_extract.py");
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(root) = exe
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
        {
            let p = root.join("scripts/web_extract.py");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

async fn run_python_web_extract(
    script: &Path,
    raw_bytes: &[u8],
    content_type: &str,
    final_url: &str,
) -> Option<(Option<String>, String, String)> {
    let safe_ctype: String = content_type
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect();
    #[cfg(windows)]
    let python_bin = "python";
    #[cfg(not(windows))]
    let python_bin = "python3";
    let mut cmd = tokio::process::Command::new(python_bin);
    cmd.arg("-I")
        .arg(script)
        .arg(format!("--content-type={safe_ctype}"))
        .arg(format!("--url={final_url}"))
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    for key in [
        "PATH",
        "HOME",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "SYSTEMROOT",
        "WINDIR",
        "USERPROFILE",
        "TEMP",
        "TMP",
        "LOCALAPPDATA",
        "APPDATA",
        "PATHEXT",
    ] {
        if let Ok(v) = std::env::var(key) {
            cmd.env(key, v);
        }
    }
    let mut child = cmd.spawn().ok()?;
    let stdin_opt = child.stdin.take();
    let payload = raw_bytes.to_vec();
    let io_fut = async move {
        let write_fut = async move {
            if let Some(mut stdin) = stdin_opt {
                let _ = stdin.write_all(&payload).await;
                let _ = stdin.shutdown().await;
            }
        };
        let wait_fut = child.wait_with_output();
        let (_, wait_res) = tokio::join!(write_fut, wait_fut);
        wait_res
    };
    let output = tokio::time::timeout(Duration::from_secs(10), io_fut)
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&stdout) {
        if let Some(obj) = v.as_object() {
            let body = obj
                .get("markdown")
                .or_else(|| obj.get("text"))
                .or_else(|| obj.get("content"))
                .and_then(|b| b.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            if !body.is_empty() {
                let title = obj
                    .get("title")
                    .and_then(|t| t.as_str())
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(ToString::to_string);
                let extractor = obj
                    .get("extractor")
                    .and_then(|e| e.as_str())
                    .map(str::trim)
                    .filter(|e| !e.is_empty())
                    .unwrap_or("web_extract.py")
                    .to_string();
                return Some((title, extractor, body));
            }
        }
    }
    Some((None, "web_extract.py".to_string(), stdout))
}

pub(crate) async fn web_fetch(url: &str, cache: &WebCache) -> Result<String> {
    let initial_safe = validate_public_url(url).await?;
    let cache_key = format!("fetch:v1:{}", initial_safe);
    if let Some(cached) = cache.get(&cache_key, WEB_CACHE_TTL_SECS) {
        return Ok(cached);
    }

    let client = shared_ssrf_client_no_redirect()?;
    let mut current_url = initial_safe;
    let mut final_resp: Option<(String, reqwest::Response)> = None;

    for hop in 0..=MAX_FETCH_REDIRECTS {
        let safe_url = validate_public_url(&current_url).await?;
        let resp = client
            .get(&safe_url)
            .timeout(Duration::from_secs(25))
            .send()
            .await
            .context("fetch request failed")?;
        if resp.status().is_redirection() {
            if hop == MAX_FETCH_REDIRECTS {
                return Err(anyhow!(
                    "web_fetch exceeded maximum redirects ({})",
                    MAX_FETCH_REDIRECTS
                ));
            }
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow!("redirect response missing Location header"))?;
            let base = reqwest::Url::parse(&safe_url)?;
            let next = base
                .join(loc.trim())
                .with_context(|| format!("invalid redirect Location '{}'", loc))?;
            current_url = next.to_string();
            continue;
        }
        final_resp = Some((safe_url, resp));
        break;
    }

    let (final_url, mut resp) =
        final_resp.ok_or_else(|| anyhow!("web_fetch failed without response"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!(
            "web_fetch returned HTTP {} for {}",
            status,
            final_url
        ));
    }
    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let mut buf: Vec<u8> = Vec::new();
    let mut truncated_bytes = false;
    while let Some(chunk) = resp.chunk().await.context("read response body")? {
        let remaining = MAX_FETCH_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            truncated_bytes = true;
            break;
        }
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated_bytes = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }

    let raw_utf8 = String::from_utf8_lossy(&buf);
    let looks_pdf =
        ctype.to_ascii_lowercase().contains("application/pdf") || buf.starts_with(b"%PDF-");
    let looks_html = !looks_pdf
        && (ctype.to_ascii_lowercase().contains("html")
            || raw_utf8.trim_start().starts_with("<!DOCTYPE")
            || raw_utf8.trim_start().starts_with("<!doctype")
            || raw_utf8.contains("<html"));

    let (title, extractor, body) = if let Some(script) = find_web_extract_script() {
        if let Some((py_title, py_ext, py_body)) =
            run_python_web_extract(&script, &buf, &ctype, &final_url).await
        {
            let resolved_title = py_title
                .or_else(|| {
                    if looks_html {
                        extract_html_title(&raw_utf8)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| extract_domain(&final_url));
            (resolved_title, py_ext, py_body)
        } else {
            fallback_extract(&raw_utf8, looks_pdf, looks_html, &final_url)
        }
    } else {
        fallback_extract(&raw_utf8, looks_pdf, looks_html, &final_url)
    };

    let (capped_body, truncated_chars) = truncate_chars(&body, MAX_EXTRACT_CHARS);
    let mut out = format!(
        "Title: {}\nURL: {}\nExtractor: {}\nBytes: {}{}\n\n{}",
        title,
        final_url,
        extractor,
        buf.len(),
        if truncated_bytes {
            " (capped at 4 MiB)"
        } else {
            ""
        },
        capped_body
    );
    if truncated_chars {
        out.push_str("\n\n[truncated at 16000 chars]");
    }
    let _ = cache.put(&cache_key, "fetch", &out);
    Ok(out)
}

fn fallback_extract(
    raw_utf8: &str,
    looks_pdf: bool,
    looks_html: bool,
    final_url: &str,
) -> (String, String, String) {
    if looks_pdf {
        return (
            extract_domain(final_url),
            "rust-pdf-unavailable".to_string(),
            "[Binary PDF fetched, but scripts/web_extract.py with pymupdf is not installed]"
                .to_string(),
        );
    }
    if looks_html {
        let title = extract_html_title(raw_utf8).unwrap_or_else(|| extract_domain(final_url));
        (title, "rust-html".to_string(), html_to_text(raw_utf8))
    } else {
        (
            extract_domain(final_url),
            "rust-plain".to_string(),
            raw_utf8.to_string(),
        )
    }
}
