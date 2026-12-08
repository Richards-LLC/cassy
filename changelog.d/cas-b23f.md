### Fixed — Factory

- Standalone factory candidate CI runs on a separate ref, so worker pushes can still supersede older tips. A cancelled workflow leaves the merge pending even if its Fast Validation check reported failure.
