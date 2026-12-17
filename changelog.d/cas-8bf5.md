### Tests — Search

- **Search batch indexing test no longer fails on slow runners** — Was: a
  test required one batch commit of 50 search entries to run at least twice
  as fast as 50 single commits, and a loaded runner measured 1.7x and failed
  unrelated deliveries. Now: the test checks that a daemon batch publishes
  every entry and counts index segments, which catches a batch that commits
  once per entry, with no clock involved.
