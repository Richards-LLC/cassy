### Fixed — Commander

- **Stopping the hub right after it starts leaves no Tailscale mapping behind** — Was: the hub took over stop signals only once it was serving, so a stop that arrived just after it published its Tailscale Serve mapping killed it and left the mapping pointing at a dead port. Now: it handles stop signals before it publishes, and a stop during startup cancels the Tailscale command, removes the mapping and exits cleanly.
