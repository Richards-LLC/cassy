Cassy Statement of work · illustrative sample
Draft for approval · prepared 29 Dec 2026 · Illustrative

# Ship guide-first branding in one Cassy release: five outcomes, two review rounds, *18 agent-hours estimated.*

The resolver that reads a project's `brand-guide/` first is finished on the brand-guide epic branch, but no published Cassy version carries it. This statement asks for approval to release it, with the fix that lets workers print PDFs inside the macOS sandbox.

What you approve

- Five outcomes, S1 to S5, each with a check you can run.
- Two review rounds before anything is published.
- No change to branch policy, release triggers, client kits or terms.

Estimate · Illustrative

**$1,170** 18 agent-hours and 3 review hours at sample rates. Not a quote.

- Approver: operator

- Basis: epic head 053299dc10

- Release base: main 3512f7f8c8

- Status: not signed

01 / 06

## The problem, the fix and what it buys

**Today:** Released Cassy (5.36.0) brands a report from the target's root `DESIGN.md`. In many product repositories that file describes the app's screens, not its documents, and the receipt cannot say which document guide a report wore.

**After this work:** Every report and SOW resolves `brand-guide/` first, records the project and the guide's revision in its receipt, and a customer document with no readable guide is refused instead of wearing house defaults.

**Benefit:** a reviewer can check that a document wore the right identity from its receipt alone, and nothing generic reaches a reader by accident.

02 / 06

## Scope and acceptance criteria

Each outcome is met only when its check passes on the release candidate. Sources are on the epic branch at 053299dc10 unless stated.

| # | Outcome | Acceptance check |
| --- | --- | --- |
| S1 | **The guide-first resolver is on main.** `brand.py` from 12da3bd7ae, 0e2e96998b and 5a6ad0096b. | `python3 scripts/test-release-report.py` passes on main (20 tests passed at 053299dc10), and `cas deliverable brand --root .` in a Cassy checkout names `brand-guide/README.md` as its guide. |
| S2 | **The `--brand-guide <dir>` selector ships.** A guide kept outside the product checkout can brand its documents. | `cas deliverable finalize --help` from the released binary lists `--brand-guide`, and a run with it records `found_by: explicit`. |
| S3 | **Every report skill reads the guide first.** SOW delivery, feature, client, release and customer release-note templates. | The shipped skill text of all five names `brand-guide/` before `DESIGN.md`. |
| S4 | **Workers print PDFs inside the macOS sandbox.** The single-process retry from f8849f2343, already on main. | A sandboxed worker runs `cas deliverable finalize --pdf letter` with the released binary and no local workaround. |
| S5 | **Cassy's own document guide is approved.** `brand-guide/` with its three examples. | A reviewer signs off on the rendered PDFs; the guide merges with the epic. |

**Out of scope:** client product guides, how another tool presents guides, rebranding any product screen, branch policy, release triggers and any pricing or commercial terms.

03 / 06

## Two review rounds

Nothing is published between rounds. Feedback arrives as one bundle per round.

| Round | You receive | You decide |
| --- | --- | --- |
| 1 · Guide | This guide and its three example PDFs, with page previews and build receipts. | Approve the guide, or return one list of changes. |
| 2 · Release candidate | The candidate version with S1 to S4 checks run, and the receipts of one report built with it. | Publish, or hold with a reason. |

04 / 06

## Estimate Illustrative

Hours are a judgement by analogy with the three resolver commits already on the epic; they are not measured. Rates are samples chosen for this example. Cassy has no price list, and this table is not an offer.

ILLUSTRATIVE: sample hours and sample rates ($40 per agent-hour, $150 per review hour). Not a quote.

| Item | Agent-hours | Review hours | Amount |
| --- | --- | --- | --- |
| S1 Merge the resolver to main and re-run its tests | 6 | — | $240 |
| S2 Release the selector and its help text | 4 | — | $160 |
| S3 Confirm the five report skills | 3 | — | $120 |
| S4 Sandbox print check on the candidate | 2 | — | $80 |
| S5 Guide corrections after round 1 | 3 | — | $120 |
| Rounds 1 and 2: operator review | — | 3 | $450 |
| Total Illustrative | 18 | 3 | $1,170 |

05 / 06

## Assumptions

- **The epic merges cleanly.** The branch still applies to main; a conflict adds a round, not scope.
- **CI is green on the release tree.** A red main pauses the work until it is green.
- **Policy stays put.** Branch policy and release triggers do not change.
- **Client kits stay where they are.** They live in their own repositories and are not touched.
- **Machine time is not counted.** Hours cover agent and review time, not CI runners.
- **Sample numbers stay samples.** Any real estimate replaces this table before approval.

06 / 06

## Approval

- Approve as written
- Approve with the changes noted
- Decline

Left blank until a person signs. This sample is not a commitment.

| Name | Role | Decision | Date |
| --- | --- | --- | --- |
|  | Operator |  |  |

Cassy statement of work · guide-first branding release · ILLUSTRATIVE sample for the Cassy document guide.

Sources: resolver commits 12da3bd7ae, 0e2e96998b and 5a6ad0096b on the brand-guide epic at 053299dc10; print fix f8849f2343 on main at 3512f7f8c8; released binary checked as `cas 5.36.0 (39ebb98)`. Tests: `python3 scripts/test-release-report.py`, 20 passed at 053299dc10. Hours and rates are illustrative.

Markdown source: brand-guide/src/sow.md. Built with `cas deliverable finalize --audience internal --pdf letter`.
