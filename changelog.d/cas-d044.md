### Fixed — Factory

- **A passing test run is no longer rejected over an ignored helper test** — Was: a worker check whose filter also matched a changed `#[ignore]` test failed with "Selected test evidence does not match", even though every selected test passed. Now: the run records its pass, says the ignored test was skipped and claims no proof for it. A real mismatch names the condition and the tests with no PASS line.
