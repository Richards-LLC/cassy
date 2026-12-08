### Fixed — Hub

- **Hub restart replaces its own dead Tailscale Serve mapping** — Was: if the hub stopped while Tailscale reported no Serve config, the mapping came back after `tailscale up` pointing at the old hub's closed local port, and `cas hub restart --tailscale-serve` refused with "HTTPS port 443 is already owned by another mapping" until you ran `tailscale serve --https=443 off`. Now: when that mapping matches the target Cassy last tore down and nothing listens behind it, restart replaces it. A mapping Cassy didn't create, or one with a live listener, still refuses.
