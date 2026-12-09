### Fixed — Releases

- **A release no longer rebuilds Linux when main moves while its PR waits on checks** — Was: a merge landing on main between the cut and the release PR's merge gave the merge commit a tree no prebuild had built, so the release ignored the cut-time Linux build and compiled Linux again after the merge (v4.88.0 waited about 20 minutes). Now: before the merge, the cut builds the tree the merge will produce on a temporary branch and the release adopts that build, and the branch is deleted after publishing; when main did not move, nothing extra runs.
