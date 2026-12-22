### Fixed — Task start

- **A docs-refresh task is recognised however it is worded** — Was: only "refresh CODEMAP" counted, so an agent given "CODEMAP and PRODUCT_OVERVIEW refresh" was told never to edit those files, and one told "do not regenerate CODEMAP" was told to edit them. Now: either word order counts, a negated instruction does not, and task start and the lane check give the same answer.
