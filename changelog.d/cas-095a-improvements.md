### Fixed — Factory

- **A same-minute retarget no longer loses to a later note on the peer** — Was: two retargets of a parked delivery inside one minute compared equal, so a later unrelated note on the older-target machine made Cloud sync restore the older target over the newer one. Now: new proof-scope corrections also record their exact time, so the newer retarget wins on both machines; older notes keep their minute stamp.
