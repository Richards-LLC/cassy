### Removed — Verification

- **Workers no longer run a pre-park self-review** — Was: the worker skill offered `verification action=self_review`, and every park of a worker's code delivery recorded a `SELF_REVIEW_ADVISORY` note because the review was almost never run; 623 of 625 notices let the park through. Now: the action, the notice and the skill step are gone. The pre-merge verifier still reviews the delivery once, at park.
