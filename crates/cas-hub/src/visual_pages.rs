//! Visual replies (cas-3aff): an agent's HTML page, served by the hub in an
//! opaque sandbox so Commander can show it on its stage.
//!
//! The page is agent output and may run script. Threat model:
//! `docs/design/hub-web/visual-replies-threat-model.md`. The controls that
//! live here:
//!
//! - A page is reached only through a ticket that a DPoP-authenticated
//!   `SessionRead` request minted for one session, one page and one exact
//!   Commander origin. An iframe or a new tab can't carry DPoP headers, so the
//!   ticket in the path is the capability.
//! - Every response carries [`page_csp`]: CSP `sandbox` with script but
//!   without `allow-same-origin` or any `allow-top-navigation` token (opaque
//!   origin, so no Commander storage or device key, and the top window stays
//!   put), and `frame-ancestors` naming only the minting origin.
//! - Bytes come through the shared session artifact path (`artifact_proxy`),
//!   with Range, never forwarding a bearer. A published page (`art-…`) opens
//!   the artifacts attached to its session's thread. A reply's local HTML
//!   file (`file-…`) opens the files in its own directory that a file card
//!   would open.
//! - The hub adds [`STAGE_BRIDGE`] to each HTML document it serves here, so
//!   Commander can size the frame to the page.
//! - A reply's live HTML has no bytes on the machine: its ticket opens
//!   [`LIVE_PAGE`], an empty document under the same policy, and nothing beside
//!   it. The bridge writes the HTML its framing Commander posts to it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::http::HeaderValue;
use axum::response::Response;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::{StreamExt, stream};

use super::AuthContext;

/// How long a minted page ticket opens the page and its assets: a working
/// session, so a page left open keeps loading. Permission is rechecked on
/// every fetch.
pub(crate) const PAGE_TICKET_TTL: Duration = Duration::from_secs(8 * 60 * 60);

/// The page policy, shared byte for byte with the browser journey's machine
/// double so the two can't drift apart.
const PAGE_CSP_TEMPLATE: &str = include_str!("visual_page_csp.txt");

/// The CSP for a page or sub-asset framed by `frame_ancestor` (an exact,
/// already-validated origin such as `https://hub.example`).
pub(crate) fn page_csp(frame_ancestor: &str) -> String {
    PAGE_CSP_TEMPLATE
        .trim()
        .replace("{frame_ancestor}", frame_ancestor)
}

/// The one script the hub adds to a served page. It posts
/// `{stage: 1, type: "size", height}` to the framing Commander as the page
/// resizes, and takes `{stage: 1, type: "scheme", scheme}` from it.
const STAGE_BRIDGE: &str = include_str!("stage_bridge.js");

/// The page a ticket opens for a reply's live HTML: no artifact and no file.
/// The hub serves it as a doctype and the bridge, which takes the HTML from
/// the Commander that frames it, so the hub stores and receives none of it.
pub(crate) const LIVE_PAGE: &str = "stage-live";

/// A theme's scene policy (cas-0625), its own literal so the page policy can
/// change without moving it: inline script in a sandbox with no
/// `allow-same-origin`, popups or top navigation, and no hub origin as a
/// source. A blob worker can draw on an OffscreenCanvas. It inherits the
/// opaque origin and this policy, including the default denial of network
/// connections and external scripts. Only `data:` assets load.
const SCENE_CSP_TEMPLATE: &str = "sandbox allow-scripts; script-src 'unsafe-inline'; default-src 'none'; worker-src blob:; img-src data:; media-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors {frame_ancestor}";

/// The CSP for a theme's scene framed by `frame_ancestor`.
pub fn scene_csp(frame_ancestor: &str) -> String {
    SCENE_CSP_TEMPLATE.replace("{frame_ancestor}", frame_ancestor)
}

const SCENE_WRAPPER_SCRIPT: &str = include_str!("scene_wrapper.js");

/// Only fixed, hashed code runs here. Before creating its sole child it
/// intersects this policy with an exact scene-path policy on its own origin.
pub fn scene_wrapper_csp(frame_ancestor: &str) -> String {
    use sha2::Digest;
    let hash = base64::engine::general_purpose::STANDARD.encode(sha2::Sha256::digest(SCENE_WRAPPER_SCRIPT));
    format!("sandbox allow-scripts allow-same-origin; default-src 'none'; script-src 'sha256-{hash}'; style-src 'unsafe-inline'; connect-src 'none'; frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors {frame_ancestor}")
}

pub fn scene_wrapper() -> String {
    include_str!("scene_wrapper.html")
        .replace("{bootstrap}", SCENE_WRAPPER_SCRIPT)
}

/// Response marker for `security_headers`: serve this sandbox policy in
/// place of Commander's application CSP and frame denial. Only the visual
/// page route sets it; an answer without it keeps Commander's strict policy.
#[derive(Clone)]
pub(crate) struct PageContentSecurityPolicy(pub axum::http::HeaderValue);

/// The page itself: HTML only. Passed to the shared artifact byte path
/// (`artifact_proxy`), which keeps the thread, size, Range and no-bearer rules.
pub(crate) const PAGE_MIME_ALLOWLIST: &[&str] = &["text/html"];

const SCHEME_SNIFF_BYTES: usize = 16 * 1024;

const SCHEME_PAGE_LIMIT: usize = 4 * 1024 * 1024;

const MEDIA_PRELUDE_LIMIT: usize = 512;

/// The scheme Commander showed the page under, from the frame URL's `theme`.
pub(crate) fn page_scheme(theme: &str) -> Option<&'static str> {
    match theme {
        "light" => Some("light"),
        "dark" => Some("dark"),
        _ => None,
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Where the hub's own elements go in `lower`, a page's lowercased bytes:
/// after a byte-order mark, leading comments and the doctype, so the page
/// keeps its rendering mode. `None` inside an unclosed comment or doctype.
fn after_doctype(lower: &[u8]) -> Option<usize> {
    let mut at = if lower.starts_with(b"\xEF\xBB\xBF") {
        3
    } else {
        0
    };
    loop {
        while lower.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        if !lower[at..].starts_with(b"<!--") {
            break;
        }
        at += find(&lower[at..], b"-->")? + 3;
    }
    if lower[at..].starts_with(b"<!doctype") {
        at += lower[at..].iter().position(|&byte| byte == b'>')? + 1;
    }
    Some(at)
}

/// `page`, or its leading bytes, with [`STAGE_BRIDGE`] as its first script.
/// `None` when its first 16 KiB end inside a comment or the doctype.
fn with_bridge(page: &[u8]) -> Option<Vec<u8>> {
    let head = page[..page.len().min(SCHEME_SNIFF_BYTES)].to_ascii_lowercase();
    let at = after_doctype(&head)?;
    Some(
        [
            &page[..at],
            b"<script>",
            STAGE_BRIDGE.as_bytes(),
            b"</script>",
            &page[at..],
        ]
        .concat(),
    )
}

/// `page` with `scheme` as its colour scheme on screen: a screen-only
/// `color-scheme` rule after the doctype, and each `prefers-color-scheme`
/// media query in its own `<style>` elements answering for `scheme` on screen
/// and as written in print. `None` for a page that does not declare both
/// schemes, which is served as stored.
pub(crate) fn with_scheme(page: &[u8], scheme: &str) -> Option<Vec<u8>> {
    let lower = page.to_ascii_lowercase();
    let sniff = &lower[..lower.len().min(SCHEME_SNIFF_BYTES)];
    let has = |needle: &[u8]| find(sniff, needle).is_some();
    if !has(b"color-scheme") || !(has(b"light dark") || has(b"dark light")) {
        return None;
    }
    let at = after_doctype(&lower)?;
    // The bridge recognises this rule by its exact text (`stage_bridge.js`).
    let rule =
        format!("<style>@media screen{{html:root{{color-scheme:{scheme}!important}}}}</style>");
    let mut out = Vec::with_capacity(page.len() + rule.len());
    out.extend_from_slice(&page[..at]);
    out.extend_from_slice(rule.as_bytes());
    let (rest, rest_lower) = (&page[at..], &lower[at..]);
    let mut done = 0;
    while let Some(open) = find(&rest_lower[done..], b"<style").map(|found| done + found) {
        let after = open + b"<style".len();
        let Some(tag) = find(&rest_lower[after..], b">").map(|found| after + found + 1) else {
            break;
        };
        out.extend_from_slice(&rest[done..tag]);
        done = tag;
        if rest_lower[after].is_ascii_whitespace() || matches!(rest_lower[after], b'>' | b'/') {
            let end = find(&rest_lower[tag..], b"</style").map_or(rest.len(), |found| tag + found);
            out.extend_from_slice(&follow_scheme(&rest[tag..end], scheme));
            done = end;
        }
    }
    out.extend_from_slice(&rest[done..]);
    Some(out)
}

fn follow_scheme(css: &[u8], scheme: &str) -> Vec<u8> {
    let lower = css.to_ascii_lowercase();
    let mut out = Vec::with_capacity(css.len());
    let mut done = 0;
    while let Some(found) = find(&lower[done..], b"@media") {
        let start = done + found + b"@media".len();
        out.extend_from_slice(&css[done..start]);
        done = start;
        let window = &css[start..css.len().min(start + MEDIA_PRELUDE_LIMIT)];
        let Some(end) = window.iter().position(|&byte| byte == b'{') else {
            continue;
        };
        let Some(queries) = std::str::from_utf8(&window[..end])
            .ok()
            .and_then(|prelude| queries_for_scheme(prelude, scheme))
        else {
            continue;
        };
        out.push(b' ');
        out.extend_from_slice(queries.as_bytes());
        done = start + end;
    }
    out.extend_from_slice(&css[done..]);
    out
}

fn query_tokens(query: &str) -> Option<Vec<&str>> {
    let mut tokens = Vec::new();
    let mut depth = 0usize;
    let mut from: Option<usize> = None;
    for (at, ch) in query.char_indices() {
        if depth == 0 && ch.is_whitespace() {
            if let Some(start) = from.take() {
                tokens.push(&query[start..at]);
            }
        } else if ch == '(' {
            if depth == 0 {
                if let Some(start) = from.take() {
                    tokens.push(&query[start..at]);
                }
                from = Some(at);
            }
            depth += 1;
        } else if ch == ')' {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                let start = from.take()?;
                tokens.push(&query[start..=at]);
            }
        } else if depth == 0 && from.is_none() {
            from = Some(at);
        }
    }
    if depth != 0 {
        return None;
    }
    if let Some(start) = from {
        tokens.push(&query[start..]);
    }
    Some(tokens)
}

fn query_parts<'a>(tokens: &[&'a str]) -> Option<(Option<String>, Vec<&'a str>)> {
    let mut rest = tokens;
    let mut kind = None;
    if let Some((first, after)) = rest.split_first()
        && !first.starts_with('(')
    {
        kind = Some(first.to_ascii_lowercase());
        rest = match after.split_first() {
            None => after,
            Some((word, more)) if word.eq_ignore_ascii_case("and") => more,
            Some(_) => return None,
        };
    }
    let mut groups = Vec::new();
    for (at, token) in rest.iter().enumerate() {
        if at % 2 == 0 {
            if !token.starts_with('(') {
                return None;
            }
            groups.push(*token);
        } else if !token.eq_ignore_ascii_case("and") {
            return None;
        }
    }
    if groups.is_empty() || rest.len() % 2 == 0 {
        return None;
    }
    Some((kind, groups))
}

fn tested_scheme(group: &str) -> Option<&'static str> {
    let squeezed: String = group.chars().filter(|ch| !ch.is_whitespace()).collect();
    match squeezed.to_ascii_lowercase().as_str() {
        "(prefers-color-scheme:light)" => Some("light"),
        "(prefers-color-scheme:dark)" => Some("dark"),
        _ => None,
    }
}

fn queries_for_scheme(prelude: &str, scheme: &str) -> Option<String> {
    if !prelude
        .to_ascii_lowercase()
        .contains("prefers-color-scheme")
    {
        return None;
    }
    let mut queries: Vec<String> = Vec::new();
    for query in prelude.split(',') {
        let query = query.trim();
        if query.is_empty() {
            return None;
        }
        if !query.to_ascii_lowercase().contains("prefers-color-scheme") {
            queries.push(query.to_string());
            continue;
        }
        let (kind, groups) = query_parts(&query_tokens(query)?)?;
        let tested: Vec<&str> = groups
            .iter()
            .filter_map(|group| tested_scheme(group))
            .collect();
        let others: Vec<&str> = groups
            .iter()
            .copied()
            .filter(|group| tested_scheme(group).is_none())
            .collect();
        if tested.len() != 1
            || others
                .iter()
                .any(|group| group.to_ascii_lowercase().contains("prefers-color-scheme"))
        {
            return None;
        }
        if !matches!(kind.as_deref(), None | Some("screen" | "print" | "all")) {
            return None;
        }
        if tested[0] == scheme && matches!(kind.as_deref(), None | Some("screen" | "all")) {
            let screen: Vec<&str> = std::iter::once("screen")
                .chain(others.iter().copied())
                .collect();
            queries.push(screen.join(" and "));
        }
        if matches!(kind.as_deref(), None | Some("print" | "all")) {
            queries.push(format!("print and {}", groups.join(" and ")));
        }
    }
    Some(if queries.is_empty() {
        "not all".to_string()
    } else {
        queries.join(", ")
    })
}

/// `response`, an HTML document's full body, as the stage shows it: with the
/// bridge and, under `scheme`, with [`with_scheme`] applied. A document is held
/// up to [`SCHEME_PAGE_LIMIT`]; a larger one gets the bridge and streams on as
/// stored.
pub(crate) async fn stage_document(response: Response, scheme: Option<&str>) -> Response {
    let (mut parts, body) = response.into_parts();
    let mut rest = body.into_data_stream();
    let mut held = Vec::new();
    let mut failed = None;
    let mut ended = false;
    while held.len() <= SCHEME_PAGE_LIMIT {
        match rest.next().await {
            Some(Ok(chunk)) => held.extend_from_slice(&chunk),
            Some(Err(error)) => {
                failed = Some(error);
                break;
            }
            None => {
                ended = true;
                break;
            }
        }
    }
    let schemed = scheme
        .filter(|_| ended)
        .and_then(|scheme| with_scheme(&held, scheme));
    let rewritten = with_bridge(schemed.as_deref().unwrap_or(&held)).or(schemed);
    if let Some(rewritten) = &rewritten {
        let length = parts
            .headers
            .get("content-length")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<usize>().ok());
        if let Some(length) = length {
            let grown = length + rewritten.len() - held.len();
            parts
                .headers
                .insert("content-length", HeaderValue::from(grown));
        }
        parts.headers.remove("accept-ranges");
    }
    let first = Bytes::from(rewritten.unwrap_or(held));
    let tail = if failed.is_some() || ended {
        stream::empty().boxed()
    } else {
        rest.boxed()
    };
    let items = stream::iter(std::iter::once(Ok(first)).chain(failed.map(Err))).chain(tail);
    Response::from_parts(parts, Body::from_stream(items))
}

/// What a ticket opens, and on whose authority: the minting device's
/// context, rechecked live on every fetch, so revoking it closes the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PageTicket {
    pub session: String,
    pub page: String,
    pub context: AuthContext,
    pub expires: Instant,
}

/// Minted tickets, in memory only: a hub restart drops them all.
#[derive(Clone, Default)]
pub(crate) struct PageTickets {
    tickets: Arc<Mutex<HashMap<String, PageTicket>>>,
}

impl PageTickets {
    /// Mint a ticket and return it with its expiry.
    pub fn issue(
        &self,
        session: &str,
        page: &str,
        context: &AuthContext,
        now: Instant,
    ) -> (String, Instant) {
        let ticket = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let expires = now + PAGE_TICKET_TTL;
        let mut tickets = self
            .tickets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        tickets.retain(|_, held| held.expires > now);
        tickets.insert(
            ticket.clone(),
            PageTicket {
                session: session.to_owned(),
                page: page.to_owned(),
                context: context.clone(),
                expires,
            },
        );
        (ticket, expires)
    }

    /// The live ticket, or `None` when it is unknown or expired.
    pub fn resolve(&self, ticket: &str, now: Instant) -> Option<PageTicket> {
        let mut tickets = self
            .tickets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        tickets.retain(|_, held| held.expires > now);
        tickets.get(ticket).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the scene's local worker code may run alongside inline script.
    #[test]
    fn a_scene_policy_adds_inline_script_and_drops_the_hub_origin() {
        assert_eq!(
            scene_csp("https://controller.example"),
            "sandbox allow-scripts; script-src 'unsafe-inline'; default-src 'none'; worker-src blob:; img-src data:; media-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors https://controller.example"
        );
    }

    #[test]
    fn a_ticket_opens_only_until_it_expires() {
        let tickets = PageTickets::default();
        let now = Instant::now();
        let context = AuthContext {
            device_id: "device".into(),
            credential_id: "credential".into(),
            device_label: "Phone".into(),
            operator_label: "Daniel".into(),
            controller_origin: "https://controller.example".into(),
            scopes: Default::default(),
            request_id: "request".into(), preview: false,
        };
        let (ticket, expires) = tickets.issue("factory-a", "art-page", &context, now);
        assert_eq!(expires, now + PAGE_TICKET_TTL);
        assert_eq!(tickets.resolve(&ticket, now).unwrap().context, context);
        assert_eq!(tickets.resolve(&ticket, expires), None);
        assert_eq!(tickets.resolve("not-a-ticket", now), None);
    }

    #[test]
    fn a_page_that_supports_both_schemes_follows_the_one_on_screen_and_prints_as_written() {
        let before = "\u{feff} <!-- note -->\n<!DOCTYPE html>";
        let page = |first: &str, second: &str, third: &str| {
            format!(
                "\n<meta name=\"color-scheme\" content=\"light dark\"><STYLE>\
                 /* Paste this <style> block to reuse the tokens. */\
                 :root{{--ink:#111}}@media{first}{{:root{{--ink:#eee}}}}\
                 @media{second}{{.card{{color:#eee}}}}@media{third}{{.wide{{color:#eee}}}}\
                 @media print{{.card{{color:#000}}}}\
                 @media (prefers-color-scheme: dark) or (hover){{}}</style>\
                 <pre>@media (prefers-color-scheme: dark){{}}</pre>"
            )
        };
        let stored = page(
            " screen and (prefers-color-scheme: dark)",
            "(prefers-color-scheme:dark)",
            " screen and (prefers-color-scheme: dark) and (min-width: 40rem)",
        );
        let rule = |scheme: &str| {
            format!("<style>@media screen{{html:root{{color-scheme:{scheme}!important}}}}</style>")
        };
        for (scheme, followed) in [
            (
                "dark",
                page(
                    " screen",
                    " screen, print and (prefers-color-scheme:dark)",
                    " screen and (min-width: 40rem)",
                ),
            ),
            (
                "light",
                page(
                    " not all",
                    " print and (prefers-color-scheme:dark)",
                    " not all",
                ),
            ),
        ] {
            let out = with_scheme(format!("{before}{stored}").as_bytes(), scheme)
                .expect("a page that declares both");
            assert_eq!(
                String::from_utf8(out).unwrap(),
                format!("{before}{}{followed}", rule(scheme))
            );
        }
        assert_eq!(
            with_scheme(
                b"<!doctype html><meta name=color-scheme content=dark>",
                "light"
            ),
            None
        );
        assert_eq!(
            with_scheme(b"<!doctype html><body style=\"background:#fff\">", "dark"),
            None
        );
    }

    fn page_response(chunks: Vec<Result<&'static str, &'static str>>, length: usize) -> Response {
        let body = Body::from_stream(stream::iter(
            chunks
                .into_iter()
                .map(|chunk| chunk.map(Bytes::from).map_err(std::io::Error::other)),
        ));
        let mut response = Response::new(body);
        response
            .headers_mut()
            .insert("content-length", HeaderValue::from(length));
        response
            .headers_mut()
            .insert("accept-ranges", HeaderValue::from_static("bytes"));
        response
    }

    /// The length a staged response declares, checked against its body.
    async fn staged(response: Response) -> String {
        let length: usize = response.headers()["content-length"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(!response.headers().contains_key("accept-ranges"));
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(bytes.len(), length);
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn a_served_page_gets_the_bridge_and_keeps_its_length_and_its_failures() {
        let bridge = format!("<script>{STAGE_BRIDGE}</script>");
        assert!(!STAGE_BRIDGE.contains("</"), "the bridge must not end its own element");
        let doctype = "<!doctype html>";
        let meta = "<meta name=color-scheme content='light dark'>";
        let head: &'static str = Box::leak(format!("{doctype}{meta}").into_boxed_str());
        let tail = "<style>@media screen and (prefers-color-scheme: dark){}</style>";
        let response = page_response(vec![Ok(head), Ok(tail)], head.len() + tail.len());
        let text = staged(stage_document(response, Some("dark")).await).await;
        // The bridge finds the hub's scheme rule right after itself, by its text.
        let rule = "@media screen{html:root{color-scheme:dark!important}}";
        assert!(text.starts_with(&format!("{doctype}{bridge}<style>{rule}</style>")), "{text}");
        let pattern = rule.replace('{', r"\{").replace('}', r"\}").replace("dark", "(light|dark)");
        assert!(STAGE_BRIDGE.contains(&format!("/^{pattern}$/")), "the bridge must match the rule the hub writes");
        assert!(text.ends_with("<style>@media screen{}</style>"), "{text}");

        // A page with no doctype and no scheme still gets the bridge.
        let plain = page_response(vec![Ok("<h1>plain</h1>")], 14);
        let text = staged(stage_document(plain, None).await).await;
        assert_eq!(text, format!("{bridge}<h1>plain</h1>"));

        // A page too large to hold gets the bridge and streams on as stored.
        let big: &'static str = Box::leak("x".repeat(SCHEME_PAGE_LIMIT + 1).into_boxed_str());
        let huge = page_response(vec![Ok(head), Ok(big)], head.len() + big.len());
        let text = staged(stage_document(huge, Some("dark")).await).await;
        assert!(text.starts_with(&format!("{doctype}{bridge}{meta}xxx")));
        assert_eq!(text.len(), head.len() + big.len() + bridge.len());

        // Inside an unclosed comment there is no place for it: served as stored.
        let comment = page_response(vec![Ok("<!-- note")], 9);
        let comment = stage_document(comment, None).await;
        assert!(comment.headers().contains_key("accept-ranges"));
        assert_eq!(
            &axum::body::to_bytes(comment.into_body(), usize::MAX)
                .await
                .unwrap()[..],
            b"<!-- note"
        );

        let broken = page_response(vec![Ok(head), Err("upstream ended")], 99);
        let broken = stage_document(broken, Some("dark")).await;
        assert!(
            axum::body::to_bytes(broken.into_body(), usize::MAX)
                .await
                .is_err()
        );
    }
}
