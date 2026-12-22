### Changed — Developer tests

- **Test databases no longer wait for the disk** — Was: every test that opened a database waited until its writes were safely on the disk, though the test deletes that database a moment later. Now: test builds skip that wait, which took 17 to 23% off the time of the test groups measured. The 131 tests of crash recovery, locking and busy databases keep real writes, and a released `cas` contains no code that can skip them.
