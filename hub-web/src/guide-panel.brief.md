# Brief: Project directory

## Single idea

The operator keeps each project's owners, URLs, deploy path and runbooks honest from the place they already work, so the offline Hitchhiker's Guide is current on the day someone needs it.

## Hero form

A project ledger in one sheet: one row per project with its scope and owners, then the chosen project as ruled sections (People, Copyable values, CI and deploy, Procedures, Vault conventions). The row and the entry share one column, so a phone shows the same thing a desktop does.

## Emotional register

Quiet and exact. Strata tones and ruled ledgers from hub-web/DESIGN.md, identifiers in mono, one primary action per view. Drift is the only amber on the sheet, because it is the only thing that needs the operator.

## Distinctive move

Adding a project is choosing one Cassy already knows. The sheet lists the registered projects that are missing or not linked yet, shows what the machine found in the repository as evidence beside the form, and saves only what the operator reviewed.

## Deliberately omitted

No raw YAML or JSON editor, no secret fields, no 1Password or deploy controls and no generated documents. No free-form "new project" form: a project that Cassy has not registered on the machine is shown read-only. The sheet never repeats a rejected value back, and it maps nothing from the repository itself: the machine builds the draft, and the sheet shows what was read beside it.

## State and component ownership

`GuideSheet` (guide-panel.ts) owns the open sheet, the chosen machine, the scope filter and search, the open entry and the draft being edited. `guide-model.ts` owns the wire types and the pure draft helpers. main.ts owns paired machines and connections; `HubConnectionSupervisor` owns the authenticated requests.

## Interface direction

`GET /v1/guide/projects` and `GET /v1/guide/project` need machine read access. The editor uses `POST /v1/guide/save` with factory operate access. A local save carries the local revision. Preview sends the registered project key and optionally the edited entry. Sharing requires a separate create or update action after reviewing the record and infrastructure inventory. Both actions carry the reviewed checkout evidence. Updates also carry the opaque revision from that preview. A failed sync keeps the draft and only verified sharing gets a success notice.

## Acceptance and proof

HUB-J31 walks a failed import sync, a verified retry, a local backup-owner edit, a copied URL, filters and drift at 1280 light and 390 dark through the hub protocol double. The panel tests cover permissions, missing capabilities, stale saves and rejected credentials. The paired-device route test checks authorization, audit and a disposable Guide checkout.

## Critique

Scored 2026-12-28 from the HUB-J31 captures at 1280 light and 390 dark, plus scrolled captures of the full entry and edit form at both sizes.

| Dimension | Score | Evidence |
| --- | --- | --- |
| Distinctiveness | 4 | A ruled ledger with one amber drift card; import starts from what the machine read, shown beside the form. |
| Fit | 5 | Owners, copyable values, iOS and Android targets, rollback, audit date, procedures and vault names read top to bottom in the order someone on call needs them. |
| Hierarchy | 4 | One primary per view; drift leads the entry; the sticky action bar keeps Save in reach on a long form. |
| Craft | 4 | No overflow at 390; long URLs wrap with Copy held at the row end; the phone folds each fact to label over value. |
| Accessibility | 4 | Native dialog, labelled fields, fieldset legends per row, focus moved to each view's title, polite notice, 44px phone chips; print hides controls. |

Fixed from the captures: the primary in the action bar took the dialog's plain-button fill and read as disabled; the repository name and the repository URL shared one label; a long link pushed its Copy button onto its own line on a phone; a drift row repeated a path its message already named; the sheet's subtitle repeated on every view.

Not yet seen against a real hub: the walk on an assembled build is pending.
