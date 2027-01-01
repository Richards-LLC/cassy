# Visual replies: threat model

An agent can show the operator an HTML page: a report, a chart that responds to the pointer, a canvas demo, a walk-through with clips. Commander frames the page on its stage, inside the conversation, and can open it in its own tab.

Commander serves three operators on one tailnet. The pages are written by agents, and a prompt injection can steer an agent, so the page is still untrusted. The question for each control is what a steered agent gains through a page that it does not already have from its shell on the same machine. The agent can already read the project, run code and reach the network. One thing only is out of its reach: Commander's origin, whose IndexedDB holds the device key that drives every session on every paired machine.

So this feature keeps **one wall: agent bytes never run with Commander's origin and never move the top window.** Everything else a page may do. The normative Commander security rules live in the [security ADR](../../specs/2026-08-08-commander-security-architecture.md).

## What the operator gets

1. **A published page.** The agent publishes a `.html` file with the `artifact` tool and attaches the artifact id to a reply. Commander sees an attachment with `mime: text/html`.
2. **A local page.** A reply names an `.html` file by its path on the machine. Commander refers to it as `file-…`, the path in URL-safe base64. Nothing is uploaded.
3. For either, Commander asks the machine for a page ticket with a DPoP-authenticated `POST /v1/sessions/{session}/artifacts/{reference}/page`. The machine answers with `/v1/pages/{ticket}/{reference}`, and that URL becomes the frame's `src` and the tab's address.
4. The page loads what sits beside it through the same ticket, by relative URL:
   - A published page names artifacts attached to the same conversation by id, for example `<img src="art-1a2b3c4d">`. Any recorded type is served: script, JSON, a second page, media. Nothing else is a sibling: a `file-…` or `local-…` reference, or an upload's id, is a 404 under a published page's ticket, so a published page never reaches the disk.
   - A local page names files in its own directory by relative path, for example `./assets/app.js`, `./data.json`, `./chapters.vtt` or `./pages/detail.html`.
5. The machine adds one script to each HTML document it serves on this route, the stage bridge (`crates/cas-hub/src/stage_bridge.js`), so Commander can size the frame to the page.
6. **Live HTML.** A reply writes a page in an `html live` fence. Commander asks for a ticket to the reserved page `stage-live` on the same route; the machine serves an empty document with the bridge under the same response policy, and no other path under that ticket. The bridge asks the window that frames it for the document, accepts it only from that window, and writes it into the same opaque origin. Minting the ticket and every fetch of the empty page recheck what a file's fetch rechecks: the minting device is still paired with the same credential, origin and session scope, and the session is one the machine runs; anything else is the plain 404 under Commander's own policy. The HTML travels from Commander's memory to the frame by `postMessage`; the machine never receives or stores it. The page is the supervisor's reply text, which the operator's Commander already holds, so the frame is sent nothing it could not already read. The frame's own `sandbox` attribute omits pointer lock and presentation as well as `allow-same-origin` and every `allow-top-navigation` token.

## Assets

| Asset | Where it lives | Can a page reach it? |
| --- | --- | --- |
| DPoP device key (non-extractable) and opaque credential | Commander origin, IndexedDB | Never. This is the wall |
| Machine catalog and pairing state | Commander origin, IndexedDB and `localStorage` | Never |
| Commander's document and the top window | Browser | Never |
| Other sessions' artifacts; files outside the project's write roots; `.git`, `.cas`, transcripts and sessions | Machine | Never |
| The page's own content, and the files beside it | Machine | Yes. It is the agent's own output |
| The network | Browser | Yes, over `https:`. The agent can already `curl` from the machine |

## Response headers on `/v1/pages/*`

The machine sets these on every successful response of the route, the page and what it loads alike. The response never passes through Commander's document.

```text
Content-Security-Policy: sandbox allow-scripts allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox allow-downloads allow-pointer-lock allow-presentation; default-src 'self' data: blob: https:; script-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob: https:; style-src 'self' 'unsafe-inline' https:; worker-src 'self' blob:; base-uri 'self'; frame-ancestors <minting origin>
Content-Type: <the recorded type of an artifact, or the type a local file's extension names; never sniffed>
X-Content-Type-Options: nosniff
Referrer-Policy: no-referrer
Access-Control-Allow-Origin: *        (what the page loads; never the page itself)
Cache-Control: private, max-age=28800, immutable   (published artifacts)
Cache-Control: private, no-store                   (local files)
```

The policy text lives in `crates/cas-hub/src/visual_page_csp.txt`. The Rust route and the browser journey's machine double both read that file, so they can't drift apart. The route marks its response with this policy, and the machine's shared security-header layer serves it in place of Commander's own. The machine's general `X-Frame-Options: DENY` is left off these responses only; `frame-ancestors` takes its place and names exactly one origin. A refusal is a plain 404 under Commander's own strict policy.

Two tokens are absent from `sandbox` on purpose, and they are the wall:

- **No `allow-same-origin`.** The page gets an opaque origin. Its script cannot read the machine origin's storage, or Commander's storage when Commander is served from the machine, and `parent.document` throws.
- **No `allow-top-navigation` token of any kind.** The page cannot move the top window, with or without a click.

A page with an opaque origin reads its own module scripts, `fetch()` targets and fonts as cross-origin requests. That is why what the page loads answers with `Access-Control-Allow-Origin: *`. The ticket in the path is the capability, 256 random bits, and no credential is sent with these requests. The page itself carries no such header, because it is navigated to and never read by script.

A published artifact's bytes never change under its id, so the device may keep them, privately, for as long as a ticket lasts. A file on disk can change and is never stored.

### What the machine changes in a page

A served HTML document is not the stored file byte for byte.

- **The stage bridge.** The route adds one inline script after the doctype of each whole HTML document, the page and any page it links to. When framed, the script posts `{stage: 1, type: "size", height}` to its parent as the document resizes, and takes `{stage: 1, type: "scheme", scheme: "light" | "dark"}` from its parent alone. It sets `color-scheme` on the root with `!important`, so the page's own stylesheet cannot hold the old scheme. A page the route rewrote for one scheme (below) has that scheme written into its media queries, so there the script reloads the page with `?theme=` set to the new one and the route serves it afresh. It posts with target `*`; `frame-ancestors` already confines the parent to the minting Commander. Commander must accept the message only from that frame's own window and clamp the height. In a tab of its own the script does nothing.
- **The colour scheme.** Safari gives a framed page the device's colour scheme, not Commander's. The frame's URL carries `?theme=light|dark`. For the page itself with that parameter, if it is at most 4 MiB and its first 16 KiB declare both schemes, the route adds one inline `<style>` rule after the doctype, on screen only, that sets `color-scheme` on the root, and rewrites each `@media` query in the page's own `<style>` elements that tests `prefers-color-scheme`, so that on screen it answers for that scheme and in print it stays what the page wrote. A query shape the route does not read (`or`, `not`, nesting) is left as written.

A ranged read gets the stored bytes. A document whose first 16 KiB end inside a comment or the doctype is served as stored, with no bridge.

## Local files

The machine admits a local page, and each file the page loads, exactly as it admits a file card (`crates/cas-hub/src/local_image.rs`):

- The path is canonical and lies beneath one of the project's write roots, the project's own slice of the artifacts directory or a registered checkout, and is opened beneath that root without following symlinks.
- No component of the resolved path is `transcripts` or `sessions`, and none below the matched root is `.git` or `.cas`.
- The file has a known type. Raster images and PDFs are proved by their leading bytes. Other types are named by extension: HTML, SVG, AVIF, MP4, WebM, MP3, WAV, M4A, Ogg and Opus, and for a page's own use script, CSS, JSON, CSV, text, WebVTT, WebAssembly and fonts. A file with any other extension, such as `.env`, `.pem` or `.log`, is never served.

A sibling's path is relative to the page's own directory and may not contain `..`, and its real target, after every symlink, must still lie inside that directory. A page reaches down from where it sits and never up or sideways, even to a file a card of its own could open. A local page's ticket opens no other `file-…` reference.

Local files have no size cap and stream by Range with a seek, so a long screen recording plays and scrubs. Markdown alone keeps a 10 MiB bound, because Commander parses it whole in its own origin. Cloud's 25 MiB ceiling still applies to published artifacts, where it is Cloud's contract.

On the media route (`/ticket` and `/content`), an HTML file's ticket names the file and only downloads it, with `download=1`: the bytes are a page and are shown only by the page route, under the page policy. Markdown is served as sandboxed plain text. Spreadsheets, documents, slides, archives and data files are sandboxed attachments. A ticket for a local path outside the write roots, or private below them, is refused with 403 and a reason that is the same whether or not the file exists. An SVG keeps `default-src 'none'; sandbox` beside Commander's policy.

## Threats and controls

### T1: the page runs script against Commander

*Attack.* Script in the page tries to read `localStorage`, IndexedDB or `document.cookie` of the machine or Commander origin, to reach `parent.document`, or to post a forged message to Commander.

*Controls.*

- The response's own `sandbox` has no `allow-same-origin`, so the page's origin is opaque in the frame and in a tab alike. The header does not depend on Commander's `sandbox` attribute. That attribute can only narrow the header; Commander must never add `allow-same-origin` or a top-navigation token to it.
- Commander never parses, sanitizes or inserts page markup. No agent HTML reaches Commander's document.
- The only message Commander takes from a page is the bridge's size, from that frame's own window, clamped.

*Proof.* `visual_reply_page_is_ticketed_runs_in_an_opaque_sandbox_and_serves_its_thread` and `local_files_frame_pages_with_their_siblings_and_stream_large_media_by_range` assert the exact policy as the only policy on the page and on each sibling, and that it carries neither `allow-same-origin` nor `allow-top-navigation`. For what a browser has shown so far, see the first limit below.

### T2: the page sends data to another host

*Accepted.* The page may load from and call out to any `https:` host: CDN libraries, web fonts, remote images, `fetch()`. It may submit forms, open pop-ups, raise dialogs and start downloads. What it can send is its own content and the files beside it, which the agent that wrote it can already send from its shell. `Referrer-Policy: no-referrer` keeps the ticket out of `Referer`. Plain `http:` is not a source.

*Rollback.* Removing `https:` from the policy file closes the network again.

### T3: clickjacking and top-window takeover

*Attack.* The page navigates `window.top` to a phishing copy of Commander. In the other direction, a third-party site frames a ticket URL or frames Commander.

*Controls.*

- `sandbox` has no `allow-top-navigation` token. The page cannot move `top`.
- `frame-ancestors <minting origin>` means only the Commander origin that minted the ticket can embed the page.
- Commander keeps `frame-ancestors 'none'` and `X-Frame-Options: DENY`. Its chrome (file name, Close, Open original) is its own document, and a page cannot paint outside its frame.
- A pop-up the page opens is an ordinary tab. A machine URL opened that way still answers with its own policy: a page with this sandbox, Commander with its own.

*Residual.* Inside its frame a page may draw anything, including something that looks like Commander. It cannot read what the operator types elsewhere, and it cannot move the window.

### T4: privilege confusion between sessions or machines

*Attack.* A page names another session's artifact, a file outside the project, or a private path, or a ticket is replayed after the device is revoked.

*Controls.* The machine issues a page ticket only after a DPoP `SessionRead` check on that exact session, and only for an HTML page that session may read. The ticket stores the session, the page and the minting device's context, lives in memory only, and lasts eight hours, a working session, so a page left open keeps loading. Every byte goes through the shared session artifact path (`crates/cas-hub/src/artifact_proxy.rs`), which rechecks the device's live permission on every fetch and during a stream, serves only that session's thread artifacts or the local files above, and never forwards a Cloud bearer. Revoking the device closes its pages and clips at the next fetch. Media tickets on `/content` also last eight hours and are rechecked the same way.

*Proof.* Rust tests cover the following. Minting without DPoP is refused. Minting for a non-HTML file, a missing file, another session's file or a file outside the write roots gives 404. Under a local page's ticket, `.git`, `.cas`, `transcripts`, `sessions`, an untyped file, a symlink out of the roots, a symlink or linked directory that leads out of the page's directory to another readable file, a `..` path and another file card each give 404 under Commander's own policy. Under a published page's ticket, a `file-…` reference to a file that opens as a card of its own, and a `local-…` reference, give 404. Another session's artifact and an unknown ticket give 404. A revoked device's page and sibling stop opening. A 26 MiB local clip answers a suffix Range with its last bytes on both routes. A unit test covers ticket expiry.

### T5: a theme's scene, where agent script runs behind Commander (cas-0625)

*Attack.* An agent-written scene runs script in a frame inside Commander's window. It tries to read or drive Commander, send data out, navigate the window away, or burn the CPU.

*Controls.* Commander frames a static hub document at `/v1/scenes/{ticket}/{id}/wrapper`, which creates one inner iframe at its literal relative sibling `scene`. No request, theme or scene content is interpolated into wrapper HTML or script. Its response CSP has `default-src 'none'`, one SHA-256-pinned bootstrap, `connect-src 'none'`, `frame-src 'self'` and `frame-ancestors` naming only the minting Commander origin. Before creating the child, the fixed bootstrap installs a second CSP with `frame-src` equal to the browser-resolved exact sibling scene URL. The policies intersect: the browser enforces this exact ticket route for child navigation, independently of Commander's unchanged visual-reply `frame-src`. A `frame-src` violation removes the inner frame. The two scene routes recheck the same ticket, theme id, MachineRead scope and live minting device; neither redirects, and every refusal is a plain 404. Direct wrapper requests require `Sec-Fetch-Dest: iframe`; the bootstrap also refuses `parent === self`, because frame-ancestors alone does not restrict top-level navigation.

*Approved ancestor exception (December 7).* Only the static trusted outer wrapper receives `sandbox="allow-scripts allow-same-origin"`. The agent-written inner frame keeps `sandbox="allow-scripts"`. Its `frame-ancestors` includes `'self'` so both the hub wrapper and minting Commander are admitted. No wildcard ancestors. The opaque child cannot read or navigate its parent or top, open popups, use storage or make network requests. This is essential when local Commander shares the wrapper's origin: only fixed trusted bytes ever execute with that origin. A foreign ancestor is refused by the response policy.

*Offline drawing.* The live scene and preview specimen share one child policy. Only the child gets `worker-src blob:`. A scene can transfer an `OffscreenCanvas` to a dedicated worker created from its own script bytes. The worker inherits the opaque origin and CSP. `default-src 'none'` still blocks connections and `script-src 'unsafe-inline'` still blocks external script imports. The opaque origin bars shared workers and storage. No worker receives Commander's origin or an additional channel.

*Channel.* Commander transfers one endpoint of a MessageChannel to the trusted wrapper using its exact target origin. The wrapper accepts one exact versioned `{scene:"hello",version:1}` with one port from `parent` only; the response ancestor policy confines that parent to the ticket's controller origin. It removes that listener, then transfers the endpoint once to the sole opaque child. Signals and state pass directly over the entangled port; there is no child window command channel or arbitrary relay. Commander receives only exact `{scene:"pong",frames,work}` telemetry. Additional fields, invalid measures, window pongs and unrelated ports do not refresh the watchdog. The only application signals are fixed v1 `time-of-day` (one enum bucket), `merge-landed` (no extra fields) and `needs-you` (nonnegative integer count); no ids, names or free text cross. Removal closes the Commander endpoint. Hidden tabs pause and do not judge the scene; reduced motion requests one still frame. A scene using a worker must honor the same state and count its worker's frames and draw time in each pong. Three visible silent seconds or three over-budget beats remove the wrapper and label it "scene paused". Removing the document also terminates its dedicated worker.

*Proof obligations.* `theme_scene_is_ticketed_and_served_in_a_script_only_sandbox` covers both routes, fixed wrapper bytes, the policy, direct refusal, ticket confinement and revocation. `scene-sandbox.spec.ts` exercises the actual static wrapper and full ancestor chain on same-origin local and cross-origin controllers, opaque child/parent/top restrictions, exact effective frame policy, foreign framing and direct refusal. Its same-origin sibling-ticket control removes only the exact-path meta pin while retaining HTTP `frame-src 'self'`; the receiver must then be reached. The foreign control relaxes both frame policies and must likewise reach its destination. These controls prove navigation containment; the wrapper's one-shot document port and second-load removal remain active and can independently prevent message delivery. The same spec reads back worker-painted pixels in Commander and the specimen, records pongs and observes the worker closing after silence. With the policy removed, the loopback receiver must see the worker's fetch and script import alongside the scene's requests. The spec runs in the existing headless Commander journey CI shards with retries disabled. HUB-J10 runs the real Commander bundle: parsing navigation followed by a spin, own-load-handler navigation, post-hello navigation and forged window/port telemetry; the foreign receiver must hear nothing and silent frames must disappear. Its merge-cat fixture reacts to the real status producer and is captured, pauses while hidden and stills under reduced motion. `scene-layer.test.ts` and `theme.test.ts` cover the fixed schemas, endpoint closure, count validation, monotonic/deduplicated bounded merge receipts and reverse look transitions. Execution receipts belong to the exact delivery tip; implementation alone is not a browser proof.

*Residual.* The pre-hello self-navigation boundary is closed by the wrapper's effective `frame-src`, rather than a nonce or document-identity guess. Query/fragment variations of the authorized scene route still resolve only to that same ticketed stored scene; there are no route redirects. A compromised trusted wrapper or hub is outside this untrusted-scene model. CPU enforcement remains cooperative telemetry plus the silence watchdog; hidden time is not judged. Browser proof of the changed boundary remains required before delivery is accepted.

## Limits, stated plainly

- Browser proof so far is one loopback probe, not a Commander journey. Headless Chrome framed a page from a second origin under the policy file and the bridge script as shipped. The page's origin was `null`; reading `localStorage`, `indexedDB`, `document.cookie` and `parent.document` threw; assigning `top.location` threw and the top window stayed; a canvas drew; `fetch("./data.json")` and a module import from `./assets/app.js` succeeded, so `'self'` matches the machine for an opaque page and `Access-Control-Allow-Origin: *` is enough; and the parent received the bridge's size message from the frame's own window. A second probe posted a scheme message: a page served with the route's dark rule reloaded with `?theme=light` and computed `light`, and a page that pinned `color-scheme: dark !important` itself computed `light`. Safari, and the same checks through the real route in the Commander journey, are still owed.
- A theme's scene (T5) keeps its own, stricter policy with no network. It is its own literal in `crates/cas-hub/src/visual_pages.rs` and did not change when pages gained script.
- Agent-published WebM and MP4 upload to Cloud within its 25 MiB ceiling. Audio does not, because Cloud's upload type list excludes it; a local audio file plays from its path instead.
- The hosted Commander origin (`hub.petrastella.io`) sets its CSP outside this repository. It needs the same `frame-src` amendment before inline pages render there, and `img-src https:` before a remote image in a reply does.
- A published page is fetched server-side from its committed Cloud copy, so one that never reached Cloud can't render, and the card says why. A local page needs no upload.
- Page tickets live in memory. A machine restart drops them, and Commander asks for a new one.
