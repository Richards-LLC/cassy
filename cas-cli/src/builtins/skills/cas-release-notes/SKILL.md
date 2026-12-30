---
name: cas-release-notes
description: Use when a merge reaches staging or main, or when asked to draft or post team release notes, Slack updates or a release-notes rubric; notes for customers or a client go to cas-customer-release-notes.
metadata:
  managed_by: cas
---

# Release Notes

Use the project's release rubric as the contract. The procedure is:

1. **Ensure the rubric exists.** Check `docs/release-notes/RUBRIC.md`. If it is
   missing and the project wants release notes, copy this skill's
   `references/RUBRIC-template.md`, fill its project placeholders, and preserve
   every hard rule. If it exists, read it; local additions may tighten the
   contract but may not relax its hard rules.
2. **Draft the messages from the rubric.** Follow its deploy-target label,
   audience labels, Was → Now format, thread count, reply count and Slack
   mrkdwn shape. Put one punch in each top-level message and the supporting
   detail in its reply. Write in the target project's voice from its
   `brand-guide/README.md` (when present) and `DESIGN.md`
   ([DESIGN.md first](../design-spec/references/design-md-first.md)). Do not include internal ticket labels or
   implementation process. Lay each message out with the
   [slack-formatting](../slack-formatting/SKILL.md) skill and pass its
   self-check.
3. **Save the draft.** Write the exact postable text to
   `docs/release-notes/<date>-<topic>-slack.md` before posting.
4. **Record the receipt.** violet step 5 appends the `## POSTED` block to
   the saved draft.

Done when the saved draft carries a `## POSTED` block, or a blocked report
names the operation that stopped and keeps the partial receipts.
