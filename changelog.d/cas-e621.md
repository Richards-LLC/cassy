### Fixed — Commander

- **Parked Commander changes no longer rebuild after another one lands** — Was: a worker committed the rebuilt `hub-web/dist` with its change (one line of source renamed 116 bundle files), so every later merge of the target forced a rebuild, a new tip and another review. Now: pushing a factory lane whose own changes touch `hub-web/dist` is refused with `LANE_COMMANDER_OUTPUT` and a one-line restore command; the merge and release preparation rebuild the bundle on the target, so two independent Commander changes merge in either order with nothing to rebuild.
