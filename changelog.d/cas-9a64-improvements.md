### Fixed — Configuration

- **An empty project QA asset root now overrides the user's** — Was: `cas config set qa.asset_root ''` in a project reported success but deleted the key, so the user-level `qa.asset_root` kept binding production QA walks to the wrong bundle. Now: the empty value is saved in the project config and selects the default `hub-web/dist`.
