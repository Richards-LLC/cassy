### Fixed — QA

- **A mixed batch receipt no longer clears a landed rendered delivery it never walked** — Was: under `qa.visual_gate = "release"`, an explicit receipt listing a rendered delivery already on production beside a pending one validated only the pending delivery's journeys, so the landed one could stay NOT EXERCISED and still be dropped from the release scope. Now: once a receipt carries a production candidate, every landed rendered delivery it lists that still owes the release walk owes the same journeys and changed-state rows, or the receipt is refused.
