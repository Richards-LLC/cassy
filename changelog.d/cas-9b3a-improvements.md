### Fixed — QA

- **The release walk checks every rendered delivery already on production** — Was: under `qa.visual_gate = "release"`, a walk receipt for a delivery already merged into production cleared it from the release scope without validating any sweep, and a repository with no release tag owed nothing, so a first release passed with no visual check. Now: such a receipt discharges a delivery only when it validated a production candidate, and before the first tag every rendered delivery on production still owes the walk.
