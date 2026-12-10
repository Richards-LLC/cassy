# Phone reply contract

Routing (pane reply versus `target=operator`): [verified Commander messages](reference.md#verified-commander-messages). The same Markdown reaches the pane and Commander, which draws diagrams, colored code, tables and callouts. The operator reads a picture faster than a paragraph, so show content visually:

- Give each kind of content its form from the table below; bullets (at most 5, one line each) only when no form fits.
- Bold the decision word or the thing waiting on the operator.
- Keep prose within the `cas-supervisor` pane budget unless asked for detail. Diagrams, code blocks and tables do not count; use at most one of each, and keep a diagram to about 10 nodes for a 390 px phone.
- Paste the absolute path of a screenshot, PDF or report; Commander shows it. No ticket IDs unless asked, and no process narration.
- Success rows say what passed, for example `✅ 6 passed`. Use an explicit status token or emoji for tone; zero counts and negated failures do not mean failure. Put an actual failure in its own row with its positive count.

| Content | Form | Write | Terminal pane shows |
|---|---|---|---|
| A flow, dependency, state change or timeline | Diagram | a `mermaid` fence; `flowchart TD` stays narrow on a phone | the Mermaid source as a code block |
| Bad news, a blocker, a risk or a decision | Callout | `> [!WARNING]` for bad news or a blocker, `> [!CAUTION]` for a destructive or irreversible step, `> [!NOTE]` for a decision or context, each body line also starting with `>` | a quote block with the marker as text |
| A command, config or code | Code block | a fence with a language tag; `bash`, `ts`, `js`, `json`, `python` and `rust` are colored, `diff` opens a change view | a code block |
| A comparison of options, workers, gates or before/after | Table | a pipe table with a header and dash rule row; start and end every row with a pipe | the table |
| A screenshot or other picture of a delivery | Image | `![alt](artifact:<id>)` for a published artifact, or `![alt](<path>)` for a PNG, JPEG, WebP or GIF under `[factory] artifacts_root/<project-key>/` (absolute, or relative to that directory), at most 10 MiB; the operator taps it to enlarge | the Markdown as text |
| An image, PDF, HTML or Markdown report | File | paste the absolute path of the file under a project write root; Commander shows a preview with Open and Copy path | the path |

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

## Showing a UI delivery

Paste the absolute paths of the task's QA screenshots, PDFs or reports into the reply; Commander shows them as file cards. Use one screenshot per size or scheme the operator must judge, naming what it shows. Pair before and after when the delivery changes an existing screen. Image Markdown from the table above stays valid.

File cards accept images (PNG, JPEG, WebP, GIF), PDF, HTML and Markdown under the project's write roots: the repo and its worktrees, the factory artifacts root, Downloads and configured `factory.write_roots`. Paste the existing path directly. A refused path or unsupported file type stays text. The terminal pane shows the path.

For a before/after comparison, use image Markdown and put the two images consecutively, with alt text starting with `Before` then `After` (case-insensitive). Commander shows one swipe comparison with a draggable, keyboard-operable divider and a **Side by side** toggle. Tap either image to enlarge it in the image viewer. Different sizes fit without stretching. Separate pairs by viewport or scheme with a short caption:

```markdown
Phone, light scheme:

![Before: phone conversation](cas-task/before/phone.png)
![After: phone conversation](cas-task/after/phone.png)
```

Published `artifact:<id>` images and absolute image paths admitted by file cards can also form a pair. A single image, other alt text, or intervening prose keeps the usual separate images.
