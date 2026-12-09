### Fixed — Factory

- **A refused build-slot handoff stops relaunching the worker** — Was: a transferred task could recycle its successor repeatedly while the predecessor's slot remained blocked. Now: after one failed handoff, the worker continues on its own slot and the supervisor receives one alert. macOS retirement ignores cached process records whose live lookup reports no process, names unreadable evidence, and avoids scanning build output when process evidence refuses retirement.
