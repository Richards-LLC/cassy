import type { FullConfig } from "@playwright/test";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import { resolve } from "node:path";

export const JOURNEY_SERVER = "Commander journeys";

// GH #2291: admission and compilation belong before the journey server's
// startup deadline. Playwright runs globalSetup before any project server and
// never for --list. journey-eval already supplies a verified manifest; a named
// run prepares the same snapshot here, and only when a selected project serves it.
export default function prepareJourneySnapshot(config: FullConfig) {
  if (process.env.JOURNEY_BUILD_MANIFEST) return;
  if (!config.filteredProjects.some(project => project.webServer.some(server => server.name === JOURNEY_SERVER))) return;
  const repo = fileURLToPath(new URL("../../../", import.meta.url));
  const built = spawnSync("python3", [resolve(repo, "scripts/journey_dist.py"), "build", "--repo", repo],
    { encoding: "utf8" });
  if (built.error) throw built.error;
  process.stderr.write(built.stderr);
  if (built.status !== 0) {
    if (built.status === 75) console.error(JSON.stringify({ status: "NOT_STARTED", reason: "memory_admission" }));
    // Keep the native status: 75 means the suite never started.
    process.exit(built.status ?? 2);
  }
  process.env.JOURNEY_BUILD_MANIFEST = resolve(repo, "target/journey-dist/journey-build.json");
}
