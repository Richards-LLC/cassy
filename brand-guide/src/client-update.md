Cassy Progress update · December 2026
Operator update · 1–29 Dec 2026 · sample from real records

# December shipped 87 versions and 1,356 listed changes; *nearly three in four were fixes.*

The cadence held at 17 to 23 versions a week, and one major version, 5.0.0 on 16 December, split the factory, hooks and MCP server out of the main crate. Two finished pieces of work are waiting for a release.

**87** versions in the CHANGELOG dated 1–29 Dec

**1,356** listed changes across those versions

**73%** were fixes: 993 of 1,356 entries

**9** merges on main since 5.36.0, not yet released

- Source: CHANGELOG.md @ 3512f7f8c8

- Window: 1–29 Dec 2026

- Prepared: 29 Dec 2026

- Reader: operator

01 / 05

## The cadence held all month

One dot is one version in the CHANGELOG. Dots count versions, not their size: the 7–13 December versions listed 403 changes, the 14–20 December versions 227.

[Figure: Versions released per week, 1–29 December 2026 17, 21, 23, 21 and 5 versions in the five weeks; the highlighted dot is 5.0.0 on 16 December.]

Versions and entries by week. Source: `git show 3512f7f8c8:CHANGELOG.md | python3 brand-guide/src/data/changelog-tally.py`, saved as `src/data/december-2026.json`.

| Week | Versions | Entries | Fixed | Added | Changed | Other |
| --- | --- | --- | --- | --- | --- | --- |
| 1–6 Dec | 17 | 373 | 284 | 46 | 35 | 8 |
| 7–13 Dec | 21 | 403 | 288 | 62 | 47 | 6 |
| 14–20 Dec | 23 | 227 | 163 | 19 | 43 | 2 |
| 21–27 Dec | 21 | 316 | 242 | 37 | 35 | 2 |
| 28–29 Dec | 5 | 37 | 16 | 6 | 11 | 4 |
| Total | 87 | 1,356 | 993 | 170 | 171 | 22 |

02 / 05

## Half the changes landed in the factory and Commander

Each entry sits under one area heading in the CHANGELOG. The factory alone took a third of the month's entries.

The eight areas with the most entries, of 1,356, counted under each section heading as written: the 48 under CI do not include, for example, the 3 under Continuous integration. Shares are rounded to one decimal.

| Area | Entries | Share | Bar |
| --- | --- | --- | --- |
| Factory | 453 | 33.4% |  |
| Commander | 222 | 16.4% |  |
| CI | 48 | 3.5% |  |
| OpenCode | 31 | 2.3% |  |
| Cloud sync | 28 | 2.1% |  |
| Releases | 21 | 1.5% |  |
| Build | 18 | 1.3% |  |
| Verification | 16 | 1.2% |  |
| All other areas | 519 | 38.3% |  |

03 / 05

## Three changes worth knowing

Problem, fix and benefit. Was and Now quote each CHANGELOG entry in full; the headings and benefits are ours. Beside each heading are the version and the entry's CHANGELOG section.

### Checks run while review runs · 5.36.0 · Continuous integration

**Was:** CI waited for approval even when the queue was idle.

**Now:** It can test one pending merge while review runs. Approved work takes priority, and the tested change still needs approval.

**Benefit:** an idle queue no longer adds its wait to review time.

### The verifier's caller search has a deadline · 5.0.0 · Pre-merge verification

**Was:** The delta review's caller search scanned every file, including docs, plans, lockfiles, release notes and hidden tool state, and could take more than ten minutes.

**Now:** It searches source files only, caps the symbol count and stops after thirty seconds. A capped search tells the verifier to finish the search itself.

**Benefit:** a review spends its time on the delivery, not on the search.

### Small edits get small checks · 5.36.0 · Factory

**Was:** Editing one function could make every check parse the whole workspace because another function in the file could deny a request.

**Now:** Checks resolve permissions across files only when a changed function contains a refusal that needs that lookup.

**Benefit:** worker checks on a one-function edit stay local.

04 / 05

## How each version reports what shipped

![The hero of the Cassy v5.3.0 release report: the cas-src v5.3.0 lockup, the verdict that Codex starts lean, Antigravity watches git again and docs-only changes can land, and a change map with five dots for Sessions and two for Delivery.](../assets/evidence/release-report-v5.3.0-hero.jpg)

**The v5.3.0 release report, top of page 1.** Cropped from `docs/release-reports/v5.3.0.pdf` as committed at 053299dc10: the verdict first, then a change map with one dot per change. This update borrows the same order.

05 / 05

## In flight, and the one decision

Finished work that no published version carries yet.

| Work | State | Evidence |
| --- | --- | --- |
| Brand guides resolve first for reports and SOWs | On the epic branch | Resolver at 053299dc10; 20 renderer and resolver tests pass there. Not on main. |
| PDFs print inside the macOS worker sandbox | On main, unreleased | f8849f2343, one of 9 merges on main after the 5.36.0 tag. |
| This document guide | Draft for review | `brand-guide/` on the epic branch. |

**Decision:** merge the brand-guide epic to main, then publish one version that carries it with the sandbox print fix. **Recommendation:** yes, after the guide's review, so every report printed after it records the guide it wore.

Cassy progress update · December 2026 · sample for the Cassy document guide, built from real records.

Counts: `git show 3512f7f8c8:CHANGELOG.md | python3 brand-guide/src/data/changelog-tally.py`. A version is a dated `## [x.y.z]` heading; an entry is a top-level bullet under a `### Kind — Area` heading. Unreleased merges: `git log --first-parent --oneline v5.36.0..3512f7f8c8` (9). Tests: `python3 scripts/test-release-report.py` at 053299dc10, 20 passed.

Markdown source: brand-guide/src/client-update.md. Built with `cas deliverable finalize --audience internal --pdf letter`.
