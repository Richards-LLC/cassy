Cassy Delivery report · round 1 of 2
Brand-guide epic · resolver delivery · checked 29 Dec 2026

# Reports now resolve the project's brand guide first; *what is left is a release.*

Four of the five requirements are met with receipts measured on the epic branch. The fifth is half proven: a missing guide is refused, but the two-project render test was not run for this report.

- **R1 · Met** Guide resolved first
- **R2 · Met** Design without a guide unchanged
- **R3 · Met** Project and revision recorded
- **R4 · Met** Overrides checked
- **R5 · Partial** Refusal measured, render test not run

- Branch: brand-guide epic @ 053299dc10

- Released: no · cas 5.36.0 lacks it

- Round: 1 of 2

- Reviewer: operator

01 / 05

## Every requirement, and the evidence behind it

Requirements quoted from the epic's technical requirements. Receipts are `brand.py` runs at 053299dc10, kept with this report's review evidence.

| # | The requirement says | Status | Evidence |
| --- | --- | --- | --- |
| R1 | “Resolve the target repository's /brand-guide/ first and reference its DESIGN.md for existing identity and assets.” | Met (measured) | In a Cassy checkout the receipt names `brand-guide/README.md` (`found_by: repo`) and `brand-guide/DESIGN.md` (`found_by: brand-guide`), inheriting `DESIGN.md` and `hub-web/DESIGN.md`. |
| R2 | “Preserve existing design resolution for non-document outputs.” | Met (measured) | Without a guide, both the released 5.36.0 resolver and the epic's resolve `DESIGN.md@9f8633afb8` to the same 150,732-byte stylesheet. The epic leaves `DESIGN.md` and `hub-web/` untouched. |
| R3 | “Record the resolved project and guide revision.” | Met (measured) | Paired with the main checkout, the receipt reads `project: cas-src` with the guide's revision, digest and dirty flag, and no warning. |
| R4 | “Inspect explicit token overrides and SOW DELIVERY.md references for conflicts.” | Met (measured) | A customer run with `--tokens` is refused (`tokens-override-guide`); an internal one warns that the tokens override the guide. A differing `docs/sow/DELIVERY.md` design warns and the guide wins: `test_brand_conflicts_invalid_guide_and_tokens_override` passed. |
| R5 | “Verify the report generators on two visually distinct projects and confirm a missing guide cannot produce generic client output.” | Partial | Measured: an empty project (`no-design-md`) and an empty guide (`brand-guide-invalid`) both return no stylesheet for a customer. Not run here: the Rust test that renders two fictional projects; it runs in CI. |

02 / 05

## What changed for a report

**Was:** A report wore the target's root `DESIGN.md`, often the app's screen design, and its receipt could not say which document guide it used.

**Now:** It wears `brand-guide/` first, records the project, guide path, revision and digest, and refuses a customer document when no readable guide or design exists.

**Benefit:** the receipt alone answers “did this document wear the right identity?”, and a broken guide stops the build instead of shipping house defaults.

03 / 05

## Same identity, now on the record

Cassy's own guide inherits Strata without overriding a colour, so its documents should look exactly like the release reports before it. They do: the stylesheet is the same 150,732 bytes. What changes is the receipt.

![Top of page 1 of the v5.3.0 release report, in Strata: lockup, verdict and change map.](../assets/evidence/release-report-v5.3.0-hero.jpg)

**Before** · v5.3.0 release report, 17 Dec 2026. Brand from `DESIGN.md@9f8633afb8`; the receipt has no guide line.

![Top of page 1 of the December progress update, in the same Strata identity: lockup, verdict and four glance tiles.](../assets/evidence/client-update-hero.jpg)

**After** · December progress update, 29 Dec 2026. Brand through `brand-guide/DESIGN.md`; identical stylesheet, guide recorded.

### The receipts, trimmed to the lines that decide

```text
R1  brand.py --root . --audience customer          (Cassy checkout)
    guide   brand-guide/README.md   found_by: repo
    design  brand-guide/DESIGN.md   found_by: brand-guide
            inherits DESIGN.md@9f8633afb8, hub-web/DESIGN.md@dd3f064717
    source  design-md-css   css 150,732 bytes   findings: none
```

```text
R4  brand.py --root . --tokens design-tokens.json --audience customer
    source  none   css none
    finding tokens-override-guide: --tokens cannot override a
            brand-guide-managed customer deliverable
```

```text
R5  brand.py --root <empty project> --audience customer
    source  none   css none   finding no-design-md
    brand.py --root <project with an empty brand-guide/> --audience customer
    source  none   css none   finding brand-guide-invalid
```

04 / 05

## One decision

**Release it.** Merge the epic to main once this guide is approved, then publish one version that carries the resolver with the macOS sandbox print fix (f8849f2343, already on main). **Recommendation:** yes. Until then, `cas deliverable` in released Cassy keeps resolving `DESIGN.md`, which for Cassy gives the same look but no guide record.

05 / 05

## Review rounds and provenance

Two rounds, as in the statement of work.

| Round | Delivered | Status |
| --- | --- | --- |
| 1 | 29 Dec 2026: resolver on the epic, this guide and three examples | Awaiting review |
| 2 | Release candidate with the S1 to S4 checks | Not started |

Cassy delivery report · guide-first document branding · round 1 · sample for the Cassy document guide, built from real records.

Resolver: `crates/cas-delivery/src/deliverable/assets/brand.py` at 053299dc10 (commits 12da3bd7ae, 0e2e96998b, 5a6ad0096b), run with `--defaults cas-cli/src/builtins/skills/design-spec/references/design-tokens.json --required-roles bg,surface,surface-hero,ink,line,verdict,evidence`. Released resolver: `cas deliverable brand --root .` from cas 5.36.0 (39ebb98). Tests: `python3 scripts/test-release-report.py`, 20 passed. Not run: `deliverable_cross_checkout_brand_guide_renders_distinct_targets_and_records_revisions` (Rust, CI).

Markdown source: brand-guide/src/delivery-report.md. Built with `cas deliverable finalize --audience internal --pdf letter`.
