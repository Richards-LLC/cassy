import { test, expect, journeyPart } from "./journey";
import { SCOPES } from "./hub-double";
import { ATLAS } from "./world";
import type { Page, Route } from "@playwright/test";

const sheet = (page: Page) => page.locator(".guide-sheet");
const KEY = "github.com/richards-llc/gabber-studio";
const REPO_URL = "https://github.com/Richards-LLC/gabber-studio";
const conventions = (slug: string) => ({ vaults: { dev: `ps-${slug}-dev`, prod: `ps-${slug}-prod` }, service_account: `sa-ps-${slug}-dev`, env_files: [".env.op"] });
const NO_FINDINGS = { files: {}, workflows: [], targets: [], identifiers: [], env: { files: [".env.op"], declared: [], referenced: 0, missing: {} }, docs: [], notes: [] };
// The hub's shape: a linked project with a checkout on the machine carries its scan; one without has scan null.
const linked = <P extends object>(project: P, revision = "r1", scan: object | null = null) => ({ revision, state: "linked", project, scan, scan_error: null, drift: [] as object[] });

const OZER = linked({
  slug: "ozer", name: "Ozer", repo: "Richards-LLC/ozer-health", classification: "assigned", classification_reason: "Core client project",
  scope: "client", cassy_project_id: "github.com/richards-llc/ozer-health", primary_owner: "Daniel V", backup_owner: "Sam K", slack_channel: "ozer-internal",
  ...conventions("ozer"), rehearsal_status: "verified",
  docs: [{ title: "On-call handbook", url: "https://github.com/Richards-LLC/ozer-health/blob/main/docs/ON_CALL.md", link_status: "verified" }],
  strings: [
    { key: "production_url", label: "Production", value: "https://app.ozer.example", kind: "url" },
    { key: "ios_bundle_id", label: "iOS bundle ID", value: "health.ozer.app", kind: "identifier" },
    { key: "sentry", label: "Sentry project", value: "ozer-mobile", kind: "identifier" },
  ],
  ci_deploy: {
    ci_provider: "GitHub Actions", workflows: [".github/workflows/ci.yml", ".github/workflows/eas-release.yml"], last_audited: "2026-12-20",
    targets: [
      { platform: "mobile_ios", environment: "testflight", method: "EAS Submit", url: "https://appstoreconnect.apple.com/apps/6470000000/testflight", notes: "Build number comes from the release workflow.", verified: true },
      { platform: "mobile_android", environment: "play-internal", method: "EAS Submit", verified: false },
      { platform: "api", environment: "production", method: "Fly.io", url: "https://api.ozer.example", verified: true },
    ],
    rollback: "Mobile: promote the previous build in TestFlight and Play.\nAPI: fly releases rollback, then check the health page.",
  },
  procedures: [{ title: "Ship a mobile hotfix", summary: "Out-of-cycle store release", doc_url: "https://github.com/Richards-LLC/ozer-health/blob/main/docs/HOTFIX.md", steps: ["Cut hotfix/x.y.z from the release tag", "Run the eas-release workflow on that branch", "Promote the build once smoke passes"], verified: true }],
}, "r1", { repo: "Richards-LLC/ozer-health", ...NO_FINDINGS });
const VIOLET = linked({
  slug: "violet", name: "Violet", repo: "Richards-LLC/violet", classification: "assigned", classification_reason: "Internal Slack assistant",
  scope: "internal", cassy_project_id: "github.com/richards-llc/violet", primary_owner: "Daniel V", backup_owner: "Priya N", slack_channel: null,
  ...conventions("violet"), docs: [], rehearsal_status: "unverified",
});
// The draft the core builds for a registered project that is not in the directory yet, with its scan beside it.
const PREVIEW = {
  revision: null, state: "new",
  project: {
    slug: "gabber-studio", name: "gabber-studio", repo: "Richards-LLC/gabber-studio", classification: "candidate",
    classification_reason: "Added from Cassy; owner and classification still to be decided", scope: null, cassy_project_id: KEY,
    primary_owner: "TBD", backup_owner: "TBD", slack_channel: null, ...conventions("gabber-studio"),
    docs: [{ title: "docs/RELEASE.md", url: `${REPO_URL}/blob/HEAD/docs/RELEASE.md`, link_status: "unverified" }],
    rehearsal_status: "unverified",
    strings: [
      { key: "repo_url", label: "Repository", value: REPO_URL, kind: "repo" },
      { key: "ios_bundle_id", label: "iOS bundle ID", value: "com.richards.gabberstudio", kind: "identifier" },
      { key: "android_package", label: "Android package", value: "com.richards.gabberstudio.android", kind: "identifier" },
    ],
    ci_deploy: {
      ci_provider: "GitHub Actions", workflows: [".github/workflows/ci.yml", ".github/workflows/mobile-release.yml"],
      targets: [
        { platform: "mobile_ios", environment: "testflight", method: "EAS Submit", verified: false },
        { platform: "mobile_android", environment: "play-internal", method: "EAS Submit", verified: false },
        { platform: "web", environment: "production", method: "Vercel", verified: false },
      ],
    },
    procedures: [],
  },
  scan: {
    repo: "Richards-LLC/gabber-studio", files: {},
    workflows: [{ path: ".github/workflows/ci.yml", name: "CI", triggers: ["push"] }, { path: ".github/workflows/mobile-release.yml", name: "Mobile release", triggers: ["workflow_dispatch"] }],
    targets: [
      { kind: "mobile_ios", provider: "eas", status: "detected", evidence: ["eas.json", "app.json"] },
      { kind: "mobile_android", provider: "eas", status: "detected", evidence: ["eas.json"] },
      { kind: "web", provider: "vercel", status: "uncertain", evidence: ["vercel.json"] },
    ],
    identifiers: [{ label: "iOS bundle ID", value: "com.richards.gabberstudio", source: "app.json" }, { label: "Android package", value: "com.richards.gabberstudio.android", source: "app.json" }],
    env: { files: [".env.op"], declared: ["EXPO_PUBLIC_API_URL", "SENTRY_DSN"], referenced: 3, missing: { REVENUECAT_KEY: "src/billing.ts" } },
    docs: ["docs/RELEASE.md"], notes: [],
  },
  scan_error: null, drift: [],
};
const DRIFT = [
  { kind: "workflow_changed", subject: ".github/workflows/mobile-release.yml", message: ".github/workflows/mobile-release.yml changed since this entry was saved", evidence: ".github/workflows/mobile-release.yml" },
  { kind: "env_name_missing", subject: "REVENUECAT_KEY", message: "REVENUECAT_KEY is read by src/billing.ts but not declared in .env.op", evidence: "src/billing.ts" },
];

for (const [width, colorScheme] of [[1280, "light"], [390, "dark"]] as const) {
  test.describe(`project directory ${width} ${colorScheme}`, () => {
    test.use({ viewport: { width, height: 844 }, colorScheme });
    const body = async ({ page, journey }: { page: Page; journey: any }) => {
      await journey.hub({ machines: [ATLAS], paired: ["atlas"], scopes: { atlas: [...SCOPES, "factory-operate"] } });
      let saved: any;
      let drifted = false;
      const saves: any[] = [];
      const lists: (string | null)[] = [];
      await page.route("**/v1/guide/**", async (route: Route) => {
        const headers = { "access-control-allow-origin": "*", "access-control-allow-headers": "*, authorization, dpop, content-type", "access-control-allow-methods": "*" };
        const request = route.request(), url = new URL(request.url());
        if (request.method() === "OPTIONS") return route.fulfill({ status: 204, headers });
        const gabber = saved && { ...saved, drift: drifted ? DRIFT : [] };
        if (url.pathname.endsWith("/projects")) {
          const scope = url.searchParams.get("scope");
          lists.push(scope);
          const projects = [OZER, VIOLET, ...(saved ? [saved] : [])].filter(entry => !scope || entry.project.scope === scope);
          return route.fulfill({ headers, json: { projects, importable: saved ? [] : [{ project_key: KEY, name: "gabber-studio", slug: null }] } });
        }
        if (url.pathname.endsWith("/project")) {
          const found = url.searchParams.get("key") === KEY ? gabber : [OZER, VIOLET].find(entry => entry.project.cassy_project_id === url.searchParams.get("key"));
          return found ? route.fulfill({ headers, json: found }) : route.fulfill({ status: 404, headers, json: { error: "unknown_project" } });
        }
        const sent = request.postDataJSON();
        expect(url.pathname).toBe("/v1/guide/save");
        expect(sent.project_key).toBe(KEY);
        const plan = (status: string, recovery: string | null = null) => ({
          entry: { ...(saved ?? PREVIEW), project: sent.project ?? saved?.project ?? PREVIEW.project },
          revision: saved ? `shared-${saves.length}` : null, status, recovery,
          changed: saved ? [] : Object.keys(sent.project ?? PREVIEW.project),
          evidence: saved ? "saved-snapshot" : "proposed-snapshot",
          capabilities: ["preview", "apply", "sync"],
          infra: { sources: ["vercel.json"], services: [{ vendor_name: "Vercel", category: "Hosting" }] },
          missing: [...(!saved && !sent.project ? ["primary_owner", "backup_owner"] : []), "procedures", ...(!saved ? ["infra"] : []), "ci_deploy.rollback"],
          vaults: Object.values(PREVIEW.project.vaults).map(name => ({ name, state: "unverified" })),
        });
        if (sent.action === "preview") return route.fulfill({ headers, json: plan("preview") });
        if (sent.action) {
          expect(sent.action).toEqual(saved ? { update_and_sync: { revision: `shared-${saves.length}` } } : "create_and_sync");
        } else expect(sent.base_revision).toBe(saved.revision);
        saves.push(sent);
        saved = linked(sent.project, `r${saves.length}`, PREVIEW.scan);
        const result = saves.length === 1 ? plan("sync_failed", "Check the connection and review again.") : plan("synced");
        return route.fulfill({ headers, json: sent.action ? result : saved });
      });
      const field = (path: string) => sheet(page).locator(`[name="${path}"]`);
      const openDirectory = async () => {
        await page.locator("#guide-toggle").click();
        await expect(sheet(page).getByRole("heading", { name: "Project directory" })).toBeVisible();
      };

      await journey.stage("Open the project directory", async () => {
        await journey.open();
        await openDirectory();
        await expect(sheet(page).locator(".guide-project-name")).toHaveText(["Ozer", "Violet"]);
      });
      await journey.stage("Read a project's deploy targets, rollback and runbooks", async () => {
        await sheet(page).getByRole("button", { name: /Ozer/ }).click();
        await expect(sheet(page).locator("[data-platform='mobile_ios']")).toContainText("testflight");
        await expect(sheet(page).locator("[data-platform='mobile_android']")).toContainText("play-internal");
        const { ci_deploy, procedures, vaults, service_account } = OZER.project;
        for (const recorded of [ci_deploy.rollback, ...procedures[0]!.steps, vaults.prod, service_account, "Dec 20, 2026"]) await expect(sheet(page)).toContainText(recorded);
        await sheet(page).locator(".guide-prose").scrollIntoViewIfNeeded();
      });
      await journey.stage("Import a project Cassy already knows", async () => {
        await sheet(page).getByRole("button", { name: "All projects" }).click();
        await sheet(page).getByRole("button", { name: "Import a project" }).click();
        await sheet(page).getByRole("button", { name: /gabber-studio/ }).click();
        await expect(field("name")).toHaveValue("gabber-studio");
        await expect(sheet(page).getByTestId("guide-evidence")).toContainText("eas.json");
        expect(saves).toHaveLength(0);
      });
      const notice = sheet(page).getByRole("status", { name: "Project directory notice" });
      const press = (name: string) => sheet(page).getByRole("button", { name, exact: true }).click();
      await journey.stage("Review the proposed shared entry without saving", async () => {
        await expect(sheet(page).locator(".guide-facts").filter({ hasText: "Initially missing" })).toContainText("Primary owner, Backup owner");
        await field("name").fill("Gabber Studio");
        await field("scope").selectOption("client");
        await field("primary_owner").fill("Daniel V");
        await field("backup_owner").fill("Sam K");
        await press("Review sync");
        await expect(sheet(page).getByRole("heading", { name: "Review Gabber Studio" })).toBeVisible();
        await expect(sheet(page)).toContainText("share the entire project record and its infrastructure snapshot");
        await expect(sheet(page)).toContainText("Daniel V · backup Sam K");
        await expect(sheet(page)).toContainText("Infrastructure, Rollback");
        await expect(sheet(page)).toContainText("Vercel · Hosting");
        await expect(sheet(page)).toContainText("vercel.json");
        await expect(sheet(page)).toContainText(KEY);
        expect(saves).toHaveLength(0);
      });
      await journey.stage("Keep the local changes when sync fails", async () => {
        await press("Create and sync");
        await expect(notice).toContainText("Sync failed");
        await expect(notice).not.toContainText("synced");
        await expect(field("backup_owner")).toHaveValue("Sam K");
        expect(saves).toEqual([{ project_key: KEY, action: "create_and_sync", evidence: "proposed-snapshot", project: { ...PREVIEW.project, name: "Gabber Studio", scope: "client", primary_owner: "Daniel V", backup_owner: "Sam K" } }]);
      });
      await journey.stage("Review again and confirm verified sync", async () => {
        await press("Review sync");
        await press("Retry sync");
        await expect(notice).toContainText("Gabber Studio synced");
        await expect(sheet(page).locator("[data-platform='mobile_ios']")).toContainText("testflight");
        expect(saves[1]).toEqual({ ...saves[0], evidence: "saved-snapshot", action: { update_and_sync: { revision: "shared-1" } } });
      });
      await journey.stage("Change the backup owner locally", async () => {
        await press("Edit");
        await field("backup_owner").fill("Priya N");
        await press("Save locally");
        await expect(notice).toContainText("Nothing shared");
        await expect(sheet(page).locator(".guide-facts").filter({ hasText: "Backup owner" })).toContainText("Priya N");
        expect(saves[2]).toEqual({ project_key: KEY, base_revision: "r2", project: { ...saves[0].project, backup_owner: "Priya N" } });
      });
      await journey.stage("Copy the repository URL", async () => {
        await sheet(page).locator(`[data-copy="${REPO_URL}"]`).click();
        await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(REPO_URL);
        await expect(sheet(page).locator(`[data-copy="${REPO_URL}"]`)).toContainText("Copied");
      });
      await journey.stage("Filter to internal, then client", async () => {
        await sheet(page).getByRole("button", { name: "All projects" }).click();
        await sheet(page).getByRole("button", { name: "Internal", exact: true }).click();
        await expect(sheet(page).locator(".guide-project-name")).toHaveText(["Violet"]);
        await sheet(page).getByRole("button", { name: "Client", exact: true }).click();
        await expect(sheet(page).locator(".guide-project-name")).toHaveText(["Ozer", "Gabber Studio"]);
        await expect(sheet(page).getByRole("button", { name: "Client", exact: true })).toHaveAttribute("aria-pressed", "true");
        expect(lists.slice(-2)).toEqual(["internal", "client"]);
      });
      await journey.stage("After a reload the entry shows drift", async () => {
        drifted = true;
        await page.reload();
        await openDirectory();
        await sheet(page).getByRole("button", { name: /Gabber Studio/ }).click();
        const drift = sheet(page).getByTestId("guide-drift");
        await expect(drift.getByRole("listitem")).toHaveCount(2);
        await expect(drift).toContainText(DRIFT[1]!.message);
        const [inner, outer] = await sheet(page).evaluate(dialog => [dialog.scrollWidth - dialog.clientWidth, dialog.getBoundingClientRect().right - innerWidth]);
        expect(inner).toBeLessThanOrEqual(0);
        expect(outer).toBeLessThanOrEqual(0);
      });
    };
    if (width === 390) test(`HUB-J31 project directory ${width} ${colorScheme}`, journeyPart, body);
    else test(`HUB-J31 project directory ${width} ${colorScheme}`, body);
  });
}
