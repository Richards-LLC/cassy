# Brief: Appearance sheet

## Single idea

The operator can compare the team's saved looks by a picture of each, then see how a favourite reads before applying it.

## Hero form

The current theme and Revert lead into a gallery of small multiples: two columns of cards, one column below 22rem. Each card opens with a 16:9 picture of Commander's desktop page in that theme and the scheme on screen, so the eye compares pages. History remains an annotated timeline below the controls, with authors and intent beside each past choice.

## Emotional register

Calm and accountable. The sheet uses Strata tokens in the active colourway, with the library palettes confined to each card's frame and strip. The typography gives each theme a name and two lines of its description. The preview carries the whole description.

## Distinctive move

A card's frame is never empty. Before its picture arrives, and on a machine that has none, the frame is the theme's own canvas with a sketch of the page in its surface, ink and action. The history's five-chip strip (canvas, surface, ink, action, link) runs as a 4px line under the frame. Pressing the card opens a still Commander specimen from the hub's preview before the Apply button can set the look.

## Deliberately omitted

The card carries the picture, the name and the start of the saved description, with no author badge, loading spinner or repeated Preview label in the grid. Moving focus through the gallery leaves the current conversation's colour and motion alone.

## State and ownership

`theme.ts` owns the current choice, the per-hub states, apply-once bookkeeping, and the fan-out of manual writes. The sheet is a lazy, body-mounted dialog like Accounts and keeps only its DOM. It renders from `ThemeController.snapshot()` and re-renders on that controller's change callback, so a repaint from another browser while the sheet is open updates it in place. The header chip reads the same snapshot. Scheme (system, light, dark) stays a per-device choice and lives in `scheme.ts`.

The gallery reads the machine-wide Cloud account's default team, or its sole team when no default is set. The same hub supplies the gallery, prepares the preview and confirms the change. The specimen follows the current viewport and scheme and runs with reduced motion.

The sheet fetches each card's picture through the paired hub connection, two at a time, into an object URL it revokes when the sheet closes. Opening a preview stops the pictures still on their way, because the hub photographs one theme at a time. A picture the sheet has settled for a scheme is not asked for again while the sheet stays open.

## Interface

Rows are real buttons and radios with names: Scheme and Colour are radio groups, history entries are buttons named "Apply <name>", Revert and Default are buttons, "Let supervisors theme Commander to their mood" is a checkbox, "Hand back to supervisors" appears only while the operator holds the theme. Revert is disabled with a stated reason when there is nothing to go back to. With no machine paired or reachable the sheet says choices apply on this device only. The palette gains "Appearance · Default theme", and Ctrl/Cmd+Alt+0 does the same thing even with no hub reachable.

## Acceptance and proof

Two browser contexts on the hub double: a set on one repaints the other. Reduced motion gives 0 ms computed durations on chrome elements. The shortcut restores the default with the hub unreachable. Everything works under the hosted CSP with no violation. Strict visual QA passes on the two Appearance fixtures at 1280 and 390 in light and dark.

## Critique

Strict visual QA passes on `appearance` and `appearance-agent-theme` at 1280, 390 and 844x390 in light and dark (captures in the task artifacts). The two repairs that came out of the first captures: the Scheme and Colour radios sit on one row each, so the sheet stays short enough that the history and the mood checkbox are visible without scrolling at 1280; and a long theme name wraps in its timeline entry instead of truncating, so the name that the verdict line gives is the name the entry gives.

| Dimension | Score | Evidence |
| --- | --- | --- |
| Distinctiveness | 4 | The five-chip strip makes each past look recognisable before it is applied; the spine and its filled current node carry the timeline. |
| Fit | 5 | Glass tokens only, the shared pill-action height and radius, Eastern 12-hour times; no inline style. |
| Hierarchy | 5 | One verdict line with Revert first, then pickers, then history, then the mood footer. |
| Accountability | 5 | Author and intent are text on the verdict line and in every entry's margin note; an agent's look is styled the same as the operator's. |
| Restraint | 4 | No picker, no CSS box, no preview-on-hover; Hand back appears only while the operator holds the theme. |
