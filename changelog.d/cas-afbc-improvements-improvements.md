### Fixed — Merge gate

- **A reverted executable bit is no longer re-accepted by the ordinary-anchor fallback** — Was: when a delivery changed text and its executable mode and the target later restored the old mode while keeping the delivered text (also after a rename), the first check dropped the path but the fallback re-walked line ownership alone and returned Superseded, so the close gate accepted a delivery whose executable effect was gone. Now: the fallback holds the delivered mode at the path the walk resolved to, so the path stays dropped until the mode is restored.
