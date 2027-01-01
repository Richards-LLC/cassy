# Phone reply contract

Routing (pane reply versus `target=operator`): [verified Commander messages](reference.md#verified-commander-messages). The same Markdown reaches the pane and Commander, which draws diagrams, colored code, tables and callouts. The operator reads a picture faster than a paragraph, so show content visually:

- On Antigravity, send one line to the operator immediately with the answer so far, before doing any work. Delegate long work to a subagent or worker and send the result when it arrives.
- Give each kind of content its form from the table below; bullets (at most 5, one line each) only when no form fits.
- Bold the decision word or the thing waiting on the operator.
- Keep prose within the `cas-supervisor` pane budget unless asked for detail. Diagrams, code blocks and tables do not count; use at most one of each, and keep a diagram to about 10 nodes for a 390 px phone.
- Paste the absolute path of a screenshot, PDF, report, spreadsheet or other file the operator needs; Commander shows it as a card with **Download**. No ticket IDs unless asked, and no process narration.
- Success rows say what passed, for example `✅ 6 passed`. Use an explicit status token or emoji for tone; zero counts and negated failures do not mean failure. Put an actual failure in its own row with its positive count.

| Content | Form | Write | Terminal pane shows |
|---|---|---|---|
| A flow, dependency, state change or timeline | Diagram | a `mermaid` fence; `flowchart TD` stays narrow on a phone | the Mermaid source as a code block |
| Numbers over time or across categories | Chart | a `chart` fence with JSON: `kind` (`line`, `bar`, `area`, `stacked`, `scatter`, `donut` or `sparkline`), `title`, `xLabel`, `yLabel`, `labels`, and `series` (`name`, numeric `values`); [examples below](#charts) | the JSON source as a code block |
| Bad news, a blocker, a risk or a decision | Callout | `> [!WARNING]` for bad news or a blocker, `> [!CAUTION]` for a destructive or irreversible step, `> [!NOTE]` for a decision or context, each body line also starting with `>` | a quote block with the marker as text |
| A command, config or code | Code block | a fence with a language tag; `bash`, `ts`, `js`, `json`, `python` and `rust` are colored, `diff` opens a change view | a code block |
| A comparison of options, workers, gates or before/after numbers | Table | a pipe table with a header and dash rule row; start and end every row with a pipe | the table |
| A screenshot, photo or other picture; [before and after pictures](#showing-a-ui-delivery) as a consecutive pair | Image | `![alt](artifact:<id>)` for a published artifact, or `![alt](<path>)` for a PNG, JPEG, WebP or GIF: an absolute path under a project write root, or a path relative to `[factory] artifacts_root/<project-key>/`; the operator taps it to enlarge | the Markdown as text |
| An image, PDF, HTML or Markdown report, or a file to hand on: `.xlsx`, `.csv`, `.docx`, `.pptx`, `.zip`, `.txt` or `.json` | File | paste the absolute path of the file under a project write root, or link it as `[Label](/absolute/path.ext)`; Commander shows a card with Download and Copy path, and a preview with Open for a report | the path |
| A walkthrough of several pictures, pages, clips or fences in order | Deck | a `deck` fence with a JSON array of items, each with a `title` and `caption`; [format below](#decks) | the JSON source as a code block |
| Something the operator should try: a control, a canvas, a sortable table | Live HTML | an `html live` fence holding one self-contained page; [rules below](#live-html) | the HTML source as a code block |
| A short choice | Reply chips | `[Ship it](reply:Ship%20it) [Hold](reply:Hold)`; make the label match the exact answer, percent-encoded after `reply:` | the same answer text and Markdown targets; the operator types their choice |
| Current work | Live task chip | `[Docs lane](task:cas-1234)`; Commander adds the task's reported state and opens Tasks & progress on tap | the label and task ID |
| A clock time | Device-local time | `[Release at 10:30 AM ET](time:2026-12-10T15:30:00Z)`; use an ISO instant with `Z` or an explicit offset | the descriptive fallback label and ISO instant |

Reply chips send only on a tap, through the same message path as the composer.
One answer retires all choices in that reply; a later free-form operator message
also retires them, and history preserves that state after reload. A refused send
leaves the choices available; an unconfirmed send keeps them locked until its outcome is known. Keep each set in one reply and offer short answers. Commander displays the decoded target as the chip text.
Task chips refresh from the conversation's task snapshot; an unknown task stays
as its label. Times use the viewing device's zone and a 12-hour clock, so always
give the label enough context for a terminal reader. Invalid Cassy targets stay
as labels and never become browser navigation links.

## Examples

Asked how a merge reaches main while CI is red:

````markdown
Merges reach main only after CI reruns the full suite on the merged tree.

```mermaid
flowchart TD
  A[Worker parks the task] --> B[Supervisor merges to the epic]
  B --> C[CI runs the full suite]
  C -->|green| D[main]
  C -->|red| B
```

```bash

# newest runs on main first

gh run list --branch "main" --limit 3
```

> [!WARNING]
> **Blocked:** CI is red on two browser checks, so nothing reaches main until they pass.

| Gate | Runs | Blocks main |
|---|---|---|
| Lane CI | checks on the exact tip | no |
| CI on the merged tree | full suite and browser checks | yes |
````

## Charts

Use a line for change over time, or bars for category comparisons. Supply a claim as the title and units in the axis label. Supported kinds are `line`, `bar`, `area`, `stacked`, `scatter`, `donut`, and `sparkline`.

Chart JSON is limited to 64 KiB and 1–8 uniquely named series. Supply 1–256 unique labels and one `values` entry per label in each series. For `scatter`, use 1–256 `points` per series as `[x, y]` pairs. For `donut`, supply exactly one series and up to 8 slices. All values and coordinates must be finite, with an absolute value of at most one trillion. `stacked` and `donut` values must be nonnegative, and a `donut` needs at least one positive value. Axis names are at most 24 characters, labels and series names 80, and title 160.

Invalid input stays source. Use JSON for the chart fence. Open Data table for every exact value or Source for the original JSON.

````markdown
```chart
{"kind":"line","title":"CI duration fell over 7 days","xLabel":"Day","yLabel":"Minutes","labels":["Mon","Tue","Wed","Thu","Fri","Sat","Sun"],"series":[{"name":"CI","values":[12,11,13,9,8,7,6]}]}
```
````

Pick the kind by the claim: `area` for a total over time, `stacked` for parts of a whole per category, `scatter` for two measures against each other, `donut` for one split, `sparkline` for several small trends side by side.

````markdown
```chart
{"kind":"scatter","title":"Bigger diffs take longer to review","xLabel":"Lines","yLabel":"Minutes","series":[{"name":"PRs","points":[[40,6],[120,14],[400,38]]}]}
```

```chart
{"kind":"donut","title":"Browser checks are half of CI time","xLabel":"Stage","yLabel":"Minutes","labels":["Build","Unit","Browser"],"series":[{"name":"Minutes","values":[6,5,11]}]}
```
````

A diagram, chart, diff or live page has **Open in Stage** on its frame: the same full-screen viewer that opens pictures, PDFs, pages and clips, where ← and → walk every item of the reply.

## Decks

Use a deck when the order tells the story: before, the change, after, the proof. The reply shows a card listing the items; **Play deck** opens the Stage with each item's caption under it and a progress rail. The operator walks it with → and ←, or by swiping the caption bar on a phone.

A deck is a JSON array of 1–24 items, at most 64 KiB. Give every item a `title` (at most 160 characters) and a `caption` (at most 500) that says what to notice. Each item is one of:

- A file: `"src"` is an absolute path a file card accepts (image, PDF, HTML, Markdown, clip or sound), an `https` image address, or `artifact:<id>`. For an artifact that is not an image, add `"kind"`: `page`, `pdf`, `video` or `audio`.
- A fence written in place: `"kind"` is `chart`, `diagram`, `diff` or `html`, and `"source"` is what the fence would hold. A chart's `source` may be the JSON object itself; in the others, write line breaks as `\n`.

An item the Stage cannot show leaves the whole deck as source, so check paths before sending.

````markdown
```deck Header fix walkthrough
[
  {"src": "/repo/qa/before-390.png", "title": "Before", "caption": "The header wraps to two lines at 390 px."},
  {"kind": "diff", "title": "The change", "caption": "One flex rule.", "source": "--- a/header.css\n+++ b/header.css\n@@ -1 +1 @@\n-flex-wrap: wrap;\n+flex-wrap: nowrap;"},
  {"src": "/repo/qa/after-390.png", "title": "After", "caption": "One line, nothing cut off."},
  {"kind": "chart", "title": "No layout cost", "caption": "Render time is flat.", "source": {"kind":"bar","title":"Render time held","xLabel":"Build","yLabel":"ms","labels":["Before","After"],"series":[{"name":"p50","values":[41,40]}]}},
  {"src": "/repo/qa/report.pdf", "title": "Full QA report", "caption": "Every size and scheme."}
]
```
````

## Live HTML

Use an `html live` fence when the operator should operate the thing, not read about it. Commander runs the page in the reply, sized to its content up to 80% of the screen, with **Open in Stage** and **Source** on its frame. Nothing is uploaded and no file is needed. Text after `live` names the frame.

- Write one self-contained document: inline `<style>` and `<script>`; libraries may load from an `https` CDN.
- The page runs in a sandbox with no access to Commander, cookies or `localStorage`, and cannot navigate the tab. Keep state in memory.
- Declare `color-scheme: light dark` and use system colors or `light-dark()` so the page follows Commander's scheme.
- A machine that has not updated shows the fence as HTML source, as the terminal pane does.

````markdown
```html live Retry budget explorer
<!doctype html>
<style>:root { color-scheme: light dark; } body { font: 15px system-ui; }</style>
<label>Retries <input id="n" type="range" min="0" max="5" value="2"></label>
<p id="out"></p>
<script>
  const n = document.getElementById("n"), out = document.getElementById("out");
  const show = () => { out.textContent = `Worst case: ${(2 ** n.value - 1) * 200} ms of backoff`; };
  n.oninput = show; show();
</script>
```
````

## Showing a UI delivery

Paste the absolute paths of the task's QA screenshots, PDFs or reports into the reply; Commander shows them as file cards. Use one screenshot per size or scheme the operator must judge, naming what it shows. Pair before and after when the delivery changes an existing screen. Image Markdown from the table above stays valid.

File cards accept images (PNG, JPEG, WebP, GIF), PDF, HTML and Markdown, which show a preview with **Open**, and `.xlsx`, `.csv`, `.docx`, `.pptx`, `.zip`, `.txt` and `.json`, which show the name and size. Every card has **Download**, which saves the original file under its own name, and a reply with two or more files adds **Download all**. Use a card whenever the operator needs the file itself, for example to attach it to a message; do not copy it somewhere for them.

The file must be under the project's write roots: the repo and its worktrees, the factory artifacts root, Downloads and configured `factory.write_roots`. Paste the existing path directly, or write `[Label](/absolute/path.ext)` to name it. A path outside the write roots is refused and Commander says why; an unsupported file type stays text. The terminal pane shows the path.

Copy an image from anywhere else into the artifacts directory named on the operator's message (`[factory] artifacts_root/<project-key>/`), never `<repo>/.cas/artifacts/`, which is private and refused.

For a before/after comparison, use image Markdown and put the two images consecutively, with alt text starting with `Before` then `After` (case-insensitive). Commander shows one swipe comparison with a draggable, keyboard-operable divider and a **Side by side** toggle. Tap either image to enlarge it in the image viewer. Different sizes fit without stretching. Separate pairs by viewport or scheme with a short caption:

```markdown
Phone, light scheme:

![Before: phone conversation](cas-task/before/phone.png)
![After: phone conversation](cas-task/after/phone.png)
```

Published `artifact:<id>` images and absolute paths under a project write root can also form a pair. A single image, other alt text, or intervening prose keeps the usual separate images.
