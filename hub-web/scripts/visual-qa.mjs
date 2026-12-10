#!/usr/bin/env node

import { createServer } from "node:http";
import { mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { existsSync, realpathSync } from "node:fs";
import { extname, join, normalize, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "vite";

import { runVisualQa } from "../../scripts/visual-qa.mjs";

export const FIXTURE_NAMES = [
  "paired-machines", "paired-machines-down", "conversations-machine-down-long", "conversations-machine-label-overlong", "conversations-list", "conversations-lanes", "conversation", "conversation-replied", "conversation-error",
  "conversation-thread", "conversation-evidence", "conversation-terminal",
  "conversation-ask", "conversation-ask-answered", "conversation-blocker", "conversation-pairs",
  "conversation-code-frames", "conversation-rich-content", "conversation-attachment", "conversation-sent-attachment", "conversation-attachment-failure", "conversation-empty", "conversation-empty-long-machine", "conversation-cassy-badge-long-machine", "conversation-composer", "conversation-keyboard", "conversation-upload-progress", "conversation-upload-refusal",
  "conversation-sessions", "conversation-earlier", "conversation-dated", "conversation-clock-ahead", "conversations-sessions",
  "conversations-session-ended",
  "conversations-session-end-error",
  "conversation-needs-pairing",
  "conversation-interrupt-unavailable",
  "conversation-raw-output",
  "supervisor-controls-model",
  "supervisor-controls-usage",
  "conversation-show-work",
  "conversation-worker-timeline",
  "conversation-visual-page",
  "attention-notice-details",
  "fleet-ops-menu",
  "fleet-ops-confirm",
  "fleet-ops-undo",
  "fleet-ops-write-access",
  "fleet-ops-write-access-confirm",
  "connection-failed-retry",
  "connection-fatal-browser",
  "pairing-step-1",
  "pairing-email",
  "pairing-code",
  "pairing-cleanup",
  "conversation-long-status",
  "conversation-loading-earlier",
  "conversation-opening",
  "conversation-mic-idle",
  "conversation-mic-listening",
  "conversation-mic-unavailable",
  "conversation-draft-too-long",
  "conversation-draft-not-saved",
  "conversation-unconfirmed-dismissed",
  "conversations-loading",
  "conversations-unpaired",
  "launch-open",
  "launch-ready",
  "launch-accounts-loading",
  "launch-signed-out",
  "launch-gateway-down",
  "launch-refused-account",
  "launch-refused-machine",
  "launch-starting",
  "accounts",
  "accounts-read-only",
  "accounts-gateway",
  "accounts-gateway-unreachable",
  "appearance",
  "appearance-agent-theme",
  "theme-specimen",
];

// cas-5c55: the specimen is every built-in colourway's strict-gate fixture, so a
// colourway that fails a pair on a themed role fails here, not in an agent's preview.
export const SPECIMEN_COLOURWAYS = ["petrol", "graphite", "midnight", "moss"];

// cas-12b7: a solved custom theme is photographed through the specimen's own `theme=served`
// path, so every rule that paints text in the action colour is read on the theme's fields.
// The negative control is the same rose with the three colours the solver emitted while the
// action colour was held at the 3:1 mark floor (3.41:1 on the dark selected tab).
const SOLVED_THEME_QUERY = "?fixture=theme-specimen&theme=served";
const PRE_FIX_ROSE = { light: { action: "#C2416B" }, dark: { action: "#CF4D75", "on-action": "#29000E" } };

export const REQUIRED_SCHEMES = ["light", "dark"];
export const REQUIRED_VIEWPORTS = [
  { name: "desktop", width: 1280, height: 800 },
  { name: "phone", width: 390, height: 844 },
  { name: "landscape", width: 844, height: 390 },
];

const here = fileURLToPath(new URL(".", import.meta.url));
const repoRoot = resolve(here, "../..");
const fixtureRoot = join(repoRoot, "hub-web", "fixtures");
const allowlistPath = join(repoRoot, "hub-web", "visual-qa-allowlist.json");
const defaultArtifactDir = join(repoRoot, "docs", "design", "hub-web", "visual-qa");

function contentType(path) {
  return {
    ".css": "text/css; charset=utf-8",
    ".html": "text/html; charset=utf-8",
    ".js": "text/javascript; charset=utf-8",
    ".map": "application/json; charset=utf-8",
    ".svg": "image/svg+xml",
    ".woff2": "font/woff2",
  }[extname(path)] ?? "application/octet-stream";
}

export async function buildFixtureSite(outputDir) {
  await build({
    configFile: false,
    logLevel: "silent",
    root: fixtureRoot,
    base: "/",
    build: {
      outDir: outputDir,
      emptyOutDir: true,
      assetsInlineLimit: 0,
      rollupOptions: {
        input: join(fixtureRoot, "index.html"),
        output: {
          entryFileNames: "fixture.js",
          chunkFileNames: "chunk-[name].js",
          assetFileNames: "assets/[name][extname]",
        },
      },
    },
  });
}

export async function serveDirectory(root) {
  const server = createServer(async (request, response) => {
    try {
      const requestUrl = new URL(request.url ?? "/", "http://127.0.0.1");
      const requested = decodeURIComponent(requestUrl.pathname === "/" ? "/index.html" : requestUrl.pathname);
      const target = resolve(root, `.${requested}`);
      const rootRelative = relative(root, target);
      if (rootRelative.startsWith("..") || rootRelative.includes(".." + "/") || !existsSync(target)) {
        response.writeHead(404);
        response.end("Not found");
        return;
      }
      const body = await readFile(target);
      response.writeHead(200, { "content-type": contentType(normalize(target)), "cache-control": "no-store" });
      response.end(body);
    } catch (error) {
      response.writeHead(500);
      response.end(error instanceof Error ? error.message : String(error));
    }
  });
  await new Promise((resolvePromise, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolvePromise);
  });
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("Fixture server did not expose a TCP port.");
  return { server, origin: `http://127.0.0.1:${address.port}` };
}

export function closeServer(server) {
  return new Promise((resolvePromise, reject) => {
    server.close((error) => error ? reject(error) : resolvePromise());
  });
}

export async function runFixtureVisualQa({ artifactDir = defaultArtifactDir, broken = false } = {}) {
  const outputDir = join(repoRoot, ".cas", "visual-qa-fixtures-build");
  await rm(outputDir, { recursive: true, force: true });
  await mkdir(outputDir, { recursive: true });
  await buildFixtureSite(outputDir);
  const rose = JSON.parse(await readFile(join(fixtureRoot, "solved-rose.json"), "utf8"));
  const serveTheme = (theme) => writeFile(join(outputDir, "preview-theme.json"), JSON.stringify(theme));
  await serveTheme(rose);
  const { server, origin } = await serveDirectory(outputDir);
  try {
    const sweep = (urls, dir) => runVisualQa({
      urls,
      artifactDir: dir,
      schemes: REQUIRED_SCHEMES,
      viewports: REQUIRED_VIEWPORTS,
      allowlistPath,
      strict: true,
    });
    const solved = `${origin}/${SOLVED_THEME_QUERY}`;
    const urls = [
      ...FIXTURE_NAMES.map((name) => `${origin}/?fixture=${name}${broken ? "&broken=1" : ""}`),
      ...SPECIMEN_COLOURWAYS.map((colourway) => `${origin}/?fixture=theme-specimen&colourway=${colourway}`),
      solved,
    ];
    try {
      const result = await sweep(urls, artifactDir);
      if (result.status !== "PASS") return result;
      await serveTheme({ ...rose, light: { ...rose.light, ...PRE_FIX_ROSE.light }, dark: { ...rose.dark, ...PRE_FIX_ROSE.dark } });
      const control = await sweep([solved], join(outputDir, "negative-control"));
      if (!control.findings.some((finding) => finding.type === "contrast")) {
        throw new Error("The pre-fix rose theme passed the strict gate: action-coloured text on a solved theme is no longer checked.");
      }
      return result;
    } catch (error) {
      const detail = error instanceof Error ? error.message : String(error);
      if (/browser|chrom(?:e|ium)|executable/i.test(detail)) {
        throw new Error(`${detail}\nInstall Chromium from hub-web with: npm exec -- playwright install chromium`);
      }
      throw error;
    }
  } finally {
    await closeServer(server);
    await rm(outputDir, { recursive: true, force: true });
  }
}

function parseArgs(argv) {
  const options = { artifactDir: process.env.VISUAL_QA_ARTIFACT_DIR ?? defaultArtifactDir, broken: false, help: false };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === "--artifact-dir") options.artifactDir = resolve(repoRoot, argv[++index]);
    else if (arg === "--broken") options.broken = true;
    else if (arg === "--help" || arg === "-h") options.help = true;
    else throw new Error(`Unknown option ${arg}`);
  }
  return options;
}

if (process.argv[1] && existsSync(process.argv[1]) && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) {
  try {
    const options = parseArgs(process.argv.slice(2));
    if (options.help) {
      console.log("Usage: npm run visual-qa [--artifact-dir DIR] [--broken]");
      process.exitCode = 0;
    } else {
      const result = await runFixtureVisualQa(options);
      if (result.status === "PASS") console.log(`PASS ${FIXTURE_NAMES.length} fixtures + ${SPECIMEN_COLOURWAYS.length} specimen colourways + 1 solved theme x ${REQUIRED_SCHEMES.length} schemes x ${REQUIRED_VIEWPORTS.length} viewports`);
      else for (const finding of result.findings) console.log(`FAIL ${finding.type} ${finding.elementPath} (${finding.url} · ${finding.scheme} · ${finding.viewport.name})`);
      process.exitCode = result.exitCode;
    }
  } catch (error) {
    console.error(error instanceof Error ? error.message : error);
    process.exitCode = 2;
  }
}
