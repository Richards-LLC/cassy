### Fixed — Hub

- **A crashed hub comes back after an update even if its port was taken** — Was: a hub started with `--port 0` had to return on the exact port the system had picked. If another program took that port after a crash, `cas update` couldn't bring the hub back. Now: it reuses the old port if it's free and otherwise takes a new one. A port you chose yourself is still never swapped.
- **A hub that fails to start says why** — Was: `cas hub start` and `cas update` mostly gave only the exit status and pointed to `hub.log`. Now: the message includes the startup error, such as the address that was already in use.
