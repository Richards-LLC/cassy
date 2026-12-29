### Fixed — Factory

- **Commander mirroring no longer delays assignments** — Was: reading supervisor
  and worker transcripts held the factory's only database writer for seconds,
  and every new line rewrote all recent replies. Now: transcripts are read
  separately, and only new or changed replies are written.
