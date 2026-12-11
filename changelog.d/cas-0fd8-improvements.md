### Fixed — Commander

- **Reload Cassy no longer lets a later command type into Grok's or agy's MCP panel** — Was: when someone else typed during a Reload Cassy walk, the walk stopped but dropped its hold on the pane while the MCP panel was still open, so the next command or queued message was typed into the panel and acted as panel controls (enable, disable, remove). Now: the pane stays held while the MCP panel is on screen, even after a daemon restart, and only then takes input again.
