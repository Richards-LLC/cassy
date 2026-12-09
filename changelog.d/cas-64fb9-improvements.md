### Fixed — Timings

- **`cas timings` dialog total is the browser's own wait** — Was: a slow launch response shifted the recorded click earlier, so the dialog showed a total longer than the browser measured (8.1 s for a 6.2 s wait). Now: the click is placed no earlier than the hub's answer and listing allow, so the dialog total is the browser's reported click-to-close time.
