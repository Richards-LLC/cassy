### Fixed — Commander

- **A theme crossfade the browser aborts no longer throws a page error** — Was: when the browser gave up on a theme crossfade ("Transition was aborted because of timeout in DOM update"), the rejected transition surfaced as an unhandled page error, which failed the connection-diagnostics journey on main. Now: the aborted crossfade is caught where it starts and the theme still repaints.
