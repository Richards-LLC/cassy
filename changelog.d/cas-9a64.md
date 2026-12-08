### Fixed — Factory

- **Production browser walks bind a project's own bundle** — Was: only `hub-web/dist` bound a walk to its built assets, so a project that commits its bundle elsewhere had a rebuilt bundle slip past an old walk, and a refusal could only name Commander's path. Now: `qa.asset_root` names the committed bundle directory, a change under it re-opens the walk, and the refusal names that root. A project that commits no bundle is bound by its candidate tree and rendered paths, as before.
