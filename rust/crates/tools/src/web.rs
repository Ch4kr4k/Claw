//! WebFetch and WebSearch

#[allow(clippy::wildcard_imports)]
use super::*;

pub(crate) fn execute_web_fetch(input: &WebFetchInput) -> Result<WebFetchOutput, String> {
    let started = Instant::now();
    // Sites with a clean API (Wikipedia, arXiv, GitHub, Semantic Scholar)
    // are read through it; if that fails, the page is fetched as usual.
    if let Some(Ok(adapted)) = source_adapters::fetch(&input.url) {
        let result = adapted.render();
        return Ok(WebFetchOutput {
            bytes: result.len(),
            code: 200,
            code_text: "OK".to_string(),
            result,
            duration_ms: started.elapsed().as_millis(),
            url: adapted.url,
        });
    }
    let client = build_http_client()?;
    let request_url = normalize_fetch_url(&input.url)?;
    let response = client
        .get(request_url.clone())
        .send()
        .map_err(|error| error.to_string())?;

    let status = response.status();
    let final_url = response.url().to_string();
    let code = status.as_u16();
    let code_text = status.canonical_reason().unwrap_or("Unknown").to_string();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    if content_type.starts_with("image/") {
        // Binary: decoding it as text only feeds the model noise.
        let bytes = response.bytes().map_err(|error| error.to_string())?.len();
        return Ok(WebFetchOutput {
            bytes,
            code,
            code_text,
            result: format!(
                "Fetched {final_url}\nThis is an image ({content_type}, {bytes} bytes). To show it to the user, put ![description]({final_url}) in the reply."
            ),
            duration_ms: started.elapsed().as_millis(),
            url: final_url,
        });
    }
    let body = response.text().map_err(|error| error.to_string())?;
    let bytes = body.len();
    let normalized = normalize_fetched_content(&body, &content_type);
    let mut result =
        summarize_web_fetch(&final_url, &input.prompt, &normalized, &body, &content_type);
    if content_type.contains("html") {
        let images = extract_image_urls(&body, &final_url);
        if !images.is_empty() {
            result.push_str("\nImages on the page (show one with ![description](url)):\n");
            for image in images {
                result.push_str(&format!("- {image}\n"));
            }
        }
    }

    Ok(WebFetchOutput {
        bytes,
        code,
        code_text,
        result,
        duration_ms: started.elapsed().as_millis(),
        url: final_url,
    })
}

pub(crate) fn execute_web_search(input: &WebSearchInput) -> Result<WebSearchOutput, String> {
    let started = Instant::now();
    let (engine, mut hits) = search_hits(&input.query)?;

    if let Some(allowed) = input.allowed_domains.as_ref() {
        hits.retain(|hit| host_matches_list(&hit.url, allowed));
    }
    if let Some(blocked) = input.blocked_domains.as_ref() {
        hits.retain(|hit| !host_matches_list(&hit.url, blocked));
    }

    dedupe_hits(&mut hits);
    hits.truncate(8);

    let summary = if hits.is_empty() {
        format!("No web search results matched the query {:?}.", input.query)
    } else {
        let rendered_hits = hits
            .iter()
            .map(|hit| match &hit.snippet {
                Some(snippet) => format!("- [{}]({})\n  {snippet}", hit.title, hit.url),
                None => format!("- [{}]({})", hit.title, hit.url),
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "Search results for {:?} (via {engine}). Include a Sources section in the final answer.\n{}",
            input.query, rendered_hits
        )
    };

    Ok(WebSearchOutput {
        query: input.query.clone(),
        results: vec![
            WebSearchResultItem::Commentary(summary),
            WebSearchResultItem::SearchResult {
                tool_use_id: String::from("web_search_1"),
                content: hits,
            },
        ],
        duration_seconds: started.elapsed().as_secs_f64(),
    })
}

/// Hits for `query` and where they came from. A configured backend
/// (`CLAWD_WEB_SEARCH_BASE_URL`) is used alone. Otherwise: the local
/// SearXNG when it answers, then DuckDuckGo (skipped for a while after it
/// answers with its bot check), then Brave Search and Bing.
pub(crate) fn search_hits(query: &str) -> Result<(String, Vec<SearchHit>), String> {
    if std::env::var_os("CLAWD_WEB_SEARCH_BASE_URL").is_some() {
        return duckduckgo_hits(query).map(|hits| ("DuckDuckGo".to_string(), hits));
    }
    if let Some(found) = search_fallback::searxng(query) {
        return Ok(found);
    }
    if !search_fallback::duckduckgo_blocked() {
        let hits = duckduckgo_hits(query).unwrap_or_default();
        if !hits.is_empty() {
            return Ok(("DuckDuckGo".to_string(), hits));
        }
        // A bot check (or no answer): leave DuckDuckGo alone for a while
        // instead of asking again on every search.
        search_fallback::block_duckduckgo();
    }
    Ok(search_fallback::search(query)
        .map(|(engine, hits)| (engine.to_string(), hits))
        .unwrap_or_else(|| ("DuckDuckGo".to_string(), Vec::new())))
}

/// DuckDuckGo's HTML results (or the configured backend's), without the
/// links back to DuckDuckGo itself that its bot-check page consists of.
pub(crate) fn duckduckgo_hits(query: &str) -> Result<Vec<SearchHit>, String> {
    let client = Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::limited(10))
        .user_agent(search_fallback::USER_AGENT)
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(build_search_url(query)?)
        .send()
        .map_err(|error| error.to_string())?;
    let final_url = response.url().clone();
    let html = response.text().map_err(|error| error.to_string())?;
    let mut hits = extract_search_hits(&html);
    if hits.is_empty() && final_url.host_str().is_some() {
        hits = extract_search_hits_from_generic_links(&html);
    }
    if std::env::var_os("CLAWD_WEB_SEARCH_BASE_URL").is_none() {
        hits.retain(|hit| !hit.url.contains("duckduckgo.com"));
    }
    Ok(hits)
}

/// Whether `host` is, or resolves to, an address on this machine or a
/// private network: loopback, RFC 1918, CGNAT, link-local (cloud metadata at
/// 169.254.169.254), unique-local IPv6, or the unspecified address. A name
/// that does not resolve counts as public.
pub(crate) fn is_private_host(host: &str) -> bool {
    use std::net::{IpAddr, ToSocketAddrs};
    fn private(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => {
                let [a, b, ..] = v4.octets();
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || (a == 100 && (64..128).contains(&b))
            }
            IpAddr::V6(v6) => {
                let first = v6.segments()[0];
                v6.is_loopback()
                    || v6.is_unspecified()
                    || (first & 0xfe00) == 0xfc00
                    || (first & 0xffc0) == 0xfe80
                    || v6
                        .to_ipv4_mapped()
                        .is_some_and(|v4| private(IpAddr::V4(v4)))
            }
        }
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return private(ip);
    }
    (host, 0)
        .to_socket_addrs()
        .is_ok_and(|mut addrs| addrs.any(|addr| private(addr.ip())))
}

/// Follows up to 10 redirects, but never from a public address to a private
/// one: WebFetch runs in claw itself, outside the shell sandbox, so a page
/// could otherwise send it to `localhost` services or the cloud metadata
/// endpoint. Asking for a private address directly still works.
pub(crate) fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let started_public = attempt
            .previous()
            .first()
            .and_then(|url| url.host_str())
            .is_some_and(|host| !is_private_host(host));
        let lands_private = attempt.url().host_str().is_none_or(is_private_host);
        if started_public && lands_private {
            let target = attempt.url().to_string();
            attempt.error(format!(
                "refused a redirect from a public page to a private address ({target}); fetch that address directly if you mean to"
            ))
        } else {
            attempt.follow()
        }
    })
}

pub(crate) fn build_http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(redirect_policy())
        .user_agent("clawd-rust-tools/0.1")
        .build()
        .map_err(|error| error.to_string())
}

pub(crate) fn normalize_fetch_url(url: &str) -> Result<String, String> {
    let parsed = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
    if parsed.scheme() == "http" {
        let host = parsed.host_str().unwrap_or_default();
        if host != "localhost" && host != "127.0.0.1" && host != "::1" {
            let mut upgraded = parsed;
            upgraded
                .set_scheme("https")
                .map_err(|()| String::from("failed to upgrade URL to https"))?;
            return Ok(upgraded.to_string());
        }
    }
    Ok(parsed.to_string())
}

pub(crate) fn build_search_url(query: &str) -> Result<reqwest::Url, String> {
    if let Ok(base) = std::env::var("CLAWD_WEB_SEARCH_BASE_URL") {
        let mut url = reqwest::Url::parse(&base).map_err(|error| error.to_string())?;
        url.query_pairs_mut().append_pair("q", query);
        return Ok(url);
    }

    let mut url = reqwest::Url::parse("https://html.duckduckgo.com/html/")
        .map_err(|error| error.to_string())?;
    url.query_pairs_mut().append_pair("q", query);
    Ok(url)
}

pub(crate) fn normalize_fetched_content(body: &str, content_type: &str) -> String {
    if content_type.contains("html") {
        html_to_readable_text(body)
    } else {
        body.trim().to_string()
    }
}

/// How much page text one fetch hands the model. It used to be a 900-char
/// preview, which on most real pages was only `<head>` scripts and JSON-LD,
/// so models re-fetched the same URL over and over looking for the article.
pub(crate) const WEB_FETCH_MAX_CONTENT_CHARS: usize = 10_000;

pub(crate) fn summarize_web_fetch(
    url: &str,
    prompt: &str,
    content: &str,
    raw_body: &str,
    content_type: &str,
) -> String {
    let mut out = format!("Fetched {url}\n");
    if content_type.contains("html") {
        if let Some(title) = extract_title(content, raw_body, content_type) {
            out.push_str(&format!("Title: {title}\n"));
        }
    }
    out.push_str(&format!("Prompt: {prompt}\nContent:\n"));
    let total = content.chars().count();
    if total <= WEB_FETCH_MAX_CONTENT_CHARS {
        out.push_str(content);
    } else {
        let shown = content
            .chars()
            .take(WEB_FETCH_MAX_CONTENT_CHARS)
            .collect::<String>();
        out.push_str(shown.trim_end());
        out.push_str(&format!(
            "\n[truncated: showing {WEB_FETCH_MAX_CONTENT_CHARS} of {total} characters of page text]"
        ));
    }
    out
}

/// Image URLs on an HTML page: `og:image` first, then `<img src>`, made
/// absolute, without data URIs, tracking pixels or duplicates.
pub(crate) fn extract_image_urls(html: &str, page_url: &str) -> Vec<String> {
    const MAX_IMAGES: usize = 12;
    let base = reqwest::Url::parse(page_url).ok();
    let mut found: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        let raw = decode_html_entities(raw.trim());
        if raw.is_empty() || raw.starts_with("data:") || found.len() >= MAX_IMAGES {
            return;
        }
        let absolute = match &base {
            Some(base) => match base.join(&raw) {
                Ok(url) => url.to_string(),
                Err(_) => return,
            },
            None => raw,
        };
        let lower = absolute.to_lowercase();
        if lower.contains("pixel") || lower.contains("1x1") || lower.contains("spacer") {
            return;
        }
        if !found.contains(&absolute) {
            found.push(absolute);
        }
    };
    let lower = html.to_lowercase();
    for (start, _) in lower.match_indices("<meta") {
        let tag = &html[start..start + lower[start..].find('>').unwrap_or(0)];
        let tag_lower = tag.to_lowercase();
        if tag_lower.contains("og:image") || tag_lower.contains("twitter:image") {
            if let Some(content) = html_attribute(tag, "content") {
                push(&content);
            }
        }
    }
    for (start, _) in lower.match_indices("<img") {
        let tag = &html[start..start + lower[start..].find('>').unwrap_or(0)];
        if let Some(src) = html_attribute(tag, "src").or_else(|| html_attribute(tag, "data-src")) {
            push(&src);
        }
    }
    found
}

/// The value of `name="..."` (or single-quoted) inside one HTML tag.
pub(crate) fn html_attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_lowercase();
    let mut search = 0;
    while let Some(found) = lower[search..].find(name) {
        let at = search + found;
        search = at + name.len();
        let before_ok = at == 0
            || lower[..at]
                .chars()
                .last()
                .is_some_and(|c| c.is_whitespace());
        let rest = lower[search..].trim_start();
        if !before_ok || !rest.starts_with('=') {
            continue;
        }
        let value_start = tag.len() - rest.len() + 1;
        let value = tag[value_start..].trim_start();
        let quote = value.chars().next()?;
        return if quote == '"' || quote == '\'' {
            value[1..].find(quote).map(|end| value[1..=end].to_string())
        } else {
            Some(
                value
                    .split(|c: char| c.is_whitespace() || c == '>')
                    .next()
                    .unwrap_or_default()
                    .to_string(),
            )
        };
    }
    None
}

/// Elements whose content is never part of the readable page.
pub(crate) const HTML_SKIPPED_ELEMENTS: &[&str] = &[
    "head", "script", "style", "noscript", "svg", "template", "iframe", "nav", "footer", "form",
    "button", "select",
];
/// Elements that start a new line in the readable text.
pub(crate) const HTML_BLOCK_ELEMENTS: &[&str] = &[
    "p",
    "div",
    "br",
    "li",
    "ul",
    "ol",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "tr",
    "table",
    "pre",
    "section",
    "article",
    "header",
    "main",
    "blockquote",
    "hr",
    "dd",
    "dt",
    "dl",
    "figure",
    "figcaption",
    "aside",
    "details",
    "summary",
];

/// A page's readable text: scripts, styles and navigation dropped, the
/// `<article>` or `<main>` region preferred (whichever holds more text: some
/// sites use `<article>` only for small cards beside the real content), and
/// line breaks kept for paragraphs, headings and list items.
pub(crate) fn html_to_readable_text(html: &str) -> String {
    let lowered = html.to_ascii_lowercase();
    let best = ["article", "main"]
        .iter()
        .filter_map(|tag| {
            let start = lowered.find(&format!("<{tag}"))?;
            let end = lowered.rfind(&format!("</{tag}>"))?;
            (start < end).then(|| readable_text_of(&html[start..end]))
        })
        .max_by_key(|text| text.chars().count())
        .filter(|text| text.chars().count() >= 200);
    best.unwrap_or_else(|| readable_text_of(html))
}

/// The `>` that ends the tag starting at `start`, skipping any `>` inside a
/// quoted attribute (Tailwind classes like `class="[&>a]:hidden"`).
pub(crate) fn tag_end(html: &str, start: usize) -> Option<usize> {
    let mut quote = None;
    for (offset, byte) in html.as_bytes()[start + 1..].iter().enumerate() {
        match (quote, byte) {
            (None, b'"' | b'\'') => quote = Some(*byte),
            (Some(open), _) if open == *byte => quote = None,
            (None, b'>') => return Some(start + 1 + offset),
            _ => {}
        }
    }
    None
}

pub(crate) fn readable_text_of(html: &str) -> String {
    // ASCII lowercasing keeps byte offsets identical to `html`.
    let lowered = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut text = String::with_capacity(html.len() / 2);
    let mut index = 0;
    while index < html.len() {
        if bytes[index] != b'<' {
            let next = html[index..]
                .find('<')
                .map_or(html.len(), |off| index + off);
            text.push_str(&html[index..next]);
            index = next;
            continue;
        }
        if lowered[index..].starts_with("<!--") {
            index = lowered[index..]
                .find("-->")
                .map_or(html.len(), |off| index + off + 3);
            continue;
        }
        let Some(close) = tag_end(html, index) else {
            break;
        };
        let inner = &lowered[index + 1..close];
        let closing = inner.starts_with('/');
        let name = inner
            .trim_start_matches('/')
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or_default();
        index = close + 1;
        if !closing && HTML_SKIPPED_ELEMENTS.contains(&name) && !inner.ends_with('/') {
            let end_tag = format!("</{name}");
            index = lowered[index..]
                .find(&end_tag)
                .and_then(|off| {
                    let at = index + off;
                    lowered[at..].find('>').map(|end| at + end + 1)
                })
                .unwrap_or(html.len());
            continue;
        }
        if name == "li" {
            // Only the opening tag breaks the line, so items stay adjacent.
            if !closing {
                text.push_str("\n- ");
            }
        } else if HTML_BLOCK_ELEMENTS.contains(&name) {
            text.push('\n');
        } else if matches!(name, "td" | "th") {
            text.push(' ');
        }
    }
    let decoded = decode_html_entities(&text);
    let mut lines: Vec<String> = Vec::new();
    let mut blank = false;
    for line in decoded.lines() {
        let line = collapse_whitespace(line);
        if line.is_empty() || line == "-" {
            if !blank && !lines.is_empty() {
                lines.push(String::new());
            }
            blank = true;
        } else {
            lines.push(line);
            blank = false;
        }
    }
    lines.join("\n").trim().to_string()
}

pub(crate) fn extract_title(content: &str, raw_body: &str, content_type: &str) -> Option<String> {
    if content_type.contains("html") {
        let lowered = raw_body.to_lowercase();
        if let Some(start) = lowered.find("<title>") {
            let after = start + "<title>".len();
            if let Some(end_rel) = lowered[after..].find("</title>") {
                let title =
                    collapse_whitespace(&decode_html_entities(&raw_body[after..after + end_rel]));
                if !title.is_empty() {
                    return Some(title);
                }
            }
        }
    }

    for line in content.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

pub(crate) fn html_to_text(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;
    let mut previous_was_space = false;

    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if in_tag => {}
            '&' => {
                text.push('&');
                previous_was_space = false;
            }
            ch if ch.is_whitespace() => {
                if !previous_was_space {
                    text.push(' ');
                    previous_was_space = true;
                }
            }
            _ => {
                text.push(ch);
                previous_was_space = false;
            }
        }
    }

    collapse_whitespace(&decode_html_entities(&text))
}

pub(crate) fn decode_html_entities(input: &str) -> String {
    const NAMED: &[(&str, &str)] = &[
        ("lt", "<"),
        ("gt", ">"),
        ("quot", "\""),
        ("apos", "'"),
        ("nbsp", " "),
        ("rsquo", "\u{2019}"),
        ("lsquo", "\u{2018}"),
        ("rdquo", "\u{201d}"),
        ("ldquo", "\u{201c}"),
        ("mdash", "\u{2014}"),
        ("ndash", "\u{2013}"),
        ("hellip", "\u{2026}"),
        ("copy", "\u{a9}"),
        ("amp", "&"),
    ];
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let decoded = after.find(';').filter(|semi| *semi <= 10).and_then(|semi| {
            let entity = &after[..semi];
            let ch = if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(String::from)
            } else if let Some(dec) = entity.strip_prefix('#') {
                dec.parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(String::from)
            } else {
                NAMED
                    .iter()
                    .find(|(name, _)| *name == entity)
                    .map(|(_, value)| (*value).to_string())
            };
            ch.map(|ch| (ch, semi))
        });
        match decoded {
            Some((ch, semi)) => {
                out.push_str(&ch);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn extract_search_hits(html: &str) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let mut remaining = html;

    while let Some(anchor_start) = remaining.find("result__a") {
        let after_class = &remaining[anchor_start..];
        let Some(href_idx) = after_class.find("href=") else {
            remaining = &after_class[1..];
            continue;
        };
        let href_slice = &after_class[href_idx + 5..];
        let Some((url, rest)) = extract_quoted_value(href_slice) else {
            remaining = &after_class[1..];
            continue;
        };
        let Some(close_tag_idx) = rest.find('>') else {
            remaining = &after_class[1..];
            continue;
        };
        let after_tag = &rest[close_tag_idx + 1..];
        let Some(end_anchor_idx) = after_tag.find("</a>") else {
            remaining = &after_tag[1..];
            continue;
        };
        let title = html_to_text(&after_tag[..end_anchor_idx]);
        let after_anchor = &after_tag[end_anchor_idx + 4..];
        if let Some(decoded_url) = decode_duckduckgo_redirect(&url) {
            hits.push(SearchHit {
                title: title.trim().to_string(),
                url: decoded_url,
                snippet: extract_result_snippet(after_anchor),
            });
        }
        remaining = after_anchor;
    }

    hits
}

/// The `result__snippet` excerpt that follows a result link, up to the next
/// result. Without it the model only sees titles and guesses the answer.
pub(crate) fn extract_result_snippet(html: &str) -> Option<String> {
    let scope = &html[..html.find("result__a").unwrap_or(html.len())];
    let start = scope.find("result__snippet")?;
    let after = &scope[start..];
    let open_end = after.find('>')? + 1;
    let body = &after[open_end..];
    let close = body.find("</a>").or_else(|| body.find("</div>"))?;
    let snippet = html_to_text(&body[..close]);
    let snippet = snippet.trim();
    (!snippet.is_empty()).then(|| snippet.to_string())
}

pub(crate) fn extract_search_hits_from_generic_links(html: &str) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    let mut remaining = html;

    while let Some(anchor_start) = remaining.find("<a") {
        let after_anchor = &remaining[anchor_start..];
        let Some(href_idx) = after_anchor.find("href=") else {
            remaining = &after_anchor[2..];
            continue;
        };
        let href_slice = &after_anchor[href_idx + 5..];
        let Some((url, rest)) = extract_quoted_value(href_slice) else {
            remaining = &after_anchor[2..];
            continue;
        };
        let Some(close_tag_idx) = rest.find('>') else {
            remaining = &after_anchor[2..];
            continue;
        };
        let after_tag = &rest[close_tag_idx + 1..];
        let Some(end_anchor_idx) = after_tag.find("</a>") else {
            remaining = &after_anchor[2..];
            continue;
        };
        let title = html_to_text(&after_tag[..end_anchor_idx]);
        if title.trim().is_empty() {
            remaining = &after_tag[end_anchor_idx + 4..];
            continue;
        }
        let decoded_url = decode_duckduckgo_redirect(&url).unwrap_or(url);
        if decoded_url.starts_with("http://") || decoded_url.starts_with("https://") {
            hits.push(SearchHit {
                title: title.trim().to_string(),
                url: decoded_url,
                snippet: None,
            });
        }
        remaining = &after_tag[end_anchor_idx + 4..];
    }

    hits
}

pub(crate) fn extract_quoted_value(input: &str) -> Option<(String, &str)> {
    let quote = input.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &input[quote.len_utf8()..];
    let end = rest.find(quote)?;
    Some((rest[..end].to_string(), &rest[end + quote.len_utf8()..]))
}

pub(crate) fn decode_duckduckgo_redirect(url: &str) -> Option<String> {
    let decoded = html_entity_decode_url(url);
    let parsed = if decoded.starts_with("http://") || decoded.starts_with("https://") {
        reqwest::Url::parse(&decoded).ok()
    } else if decoded.starts_with("//") {
        reqwest::Url::parse(&format!("https:{decoded}")).ok()
    } else if decoded.starts_with('/') {
        reqwest::Url::parse(&format!("https://duckduckgo.com{decoded}")).ok()
    } else {
        return None;
    }?;

    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if (host == "duckduckgo.com" || host.ends_with(".duckduckgo.com"))
        && (parsed.path() == "/l/" || parsed.path() == "/l")
    {
        for (key, value) in parsed.query_pairs() {
            if key == "uddg" {
                return Some(html_entity_decode_url(value.as_ref()));
            }
        }
    }

    if decoded.starts_with("http://") || decoded.starts_with("https://") {
        Some(decoded)
    } else {
        Some(parsed.to_string())
    }
}

pub(crate) fn html_entity_decode_url(url: &str) -> String {
    decode_html_entities(url)
}

pub(crate) fn host_matches_list(url: &str, domains: &[String]) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    domains.iter().any(|domain| {
        let normalized = normalize_domain_filter(domain);
        !normalized.is_empty() && (host == normalized || host.ends_with(&format!(".{normalized}")))
    })
}

pub(crate) fn normalize_domain_filter(domain: &str) -> String {
    let trimmed = domain.trim();
    let candidate = reqwest::Url::parse(trimmed)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| trimmed.to_string());
    candidate
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

pub(crate) fn dedupe_hits(hits: &mut Vec<SearchHit>) {
    let mut seen = BTreeSet::new();
    hits.retain(|hit| seen.insert(hit.url.clone()));
}
