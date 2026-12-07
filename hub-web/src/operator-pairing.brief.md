# Brief: Create a pairing link from Commander

## Single idea

The operator makes a read-only pairing link for another device from Commander, after one confirm that names where it opens and exactly what it grants, without a terminal.

## Hero form

A native dialog opened from Commands ("Create a pairing link"): the address the other device opens Commander at, the plain-words grant, the exact scopes (`machine:read, session:read, pane:read`) and "Works for 10 minutes, once"; Cancel and Create link. The answer is a card ending the conversation: the link in a copyable row, its QR, Copy link, Dismiss.

## Emotional register

Quiet and exact, like the other confirms. Reuse Strata tokens from hub-web/DESIGN.md; the QR is the one fixed black-on-white element in both schemes.

## Distinctive move

The credential never leaves the operator's device: the hub returns the link and QR to the verified device only, and the card lives in memory, not in the history, the journal or the conversation an agent could read. An expired card drops the link and QR and offers a new one.

## Deliberately omitted

No scope choice (read-only only), no list of past links, no persistence, no general operator-actions framework: exactly one action.

## State and component ownership

operator-pairing.ts owns the request and the card; operator-pairing-view.ts the dialog and card DOM; main.ts the per-conversation card map and the palette entry (shown for a pairing with `pane:input` on a hub advertising `operator_pairing`); the hub guards and audits (cas-b5c8 Rust tests).
