### Changed — Developer tests

- **Test databases no longer wait for the disk** — Was: every test that opened a database waited until its writes were safely on the disk, though the test deletes that database a moment later. Now: test builds skip that wait, which took 17 to 23% off the time of the test groups measured. Only a power cut could tell the difference, and no test causes one. A released `cas` contains no code that can skip them.
