### Fixed — CI runners

- **Soundwave runner slots stop filling RAM with job temp files** — Was: slots 1 and 2 wrote job temp files (nextest archive extractions of about 3.4 GB each, tempfile directories, linker scratch) into their RAM-backed private `/tmp`, and nothing removed them, so each slot held about 7 GB and kept growing. Now: both slots point `TMPDIR` at their disk-backed private `/var/tmp` and the job-completed hook empties it after every job.
