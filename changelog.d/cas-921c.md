### Fixed — CI

- **Workers run their crate's tests before handing in** — Was: the hand-in command only compiled a changed crate and said lane CI would run its tests, but lane CI runs no Rust tests, so the landing run was the first to fail them. Now: the command runs the unit tests of every changed crate plus the text and snapshot tests, and names what it leaves to the landing run.
