// Cassy's OpenCode 2.x plugin: records what this worker's own session does and
// asks Cassy's guards before its tools run. OpenCode runs it inside the worker's private server.
import { spawn } from "node:child_process";
import { appendFileSync, mkdirSync, readFileSync, realpathSync, renameSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const CAS_SESSION_ID = process.env.CAS_SESSION_ID || "";
// The launcher picks this id and also passes it as `--session`, so no other
// session on the server (a subagent, a second one) can be taken for the worker.
const OWN_SESSION = process.env.CAS_OPENCODE_SESSION_ID || "";
const DIRECTORY = process.env.PWD || process.cwd();
const STATE_DIR = join(process.env.CAS_ROOT || join(DIRECTORY, ".cas"), "opencode", "sessions");
const STATE_PATH = join(STATE_DIR, `${CAS_SESSION_ID}.json`);
const TRANSCRIPT_PATH = join(STATE_DIR, `${CAS_SESSION_ID}.jsonl`);
// Well inside Cassy's 30-second signal window, so a long turn or a quiet
// worker stays a fresh signal for as long as this plugin is really running.
const HEARTBEAT_MS = 10_000;

const ENDINGS = {
  "session.execution.succeeded": "idle",
  "session.execution.interrupted": "idle",
  "session.execution.failed": "error",
  "session.deleted": "deleted",
};

function readState() {
  try { return JSON.parse(readFileSync(STATE_PATH, "utf8")); } catch { return null; }
}

// Synchronous, so two callbacks cannot interleave a read and a write.
function writeState(state) {
  const temp = `${STATE_PATH}.tmp-${process.pid}`;
  writeFileSync(temp, `${JSON.stringify(state, null, 2)}\n`, { mode: 0o600 });
  renameSync(temp, STATE_PATH);
}

// A missed write must never fail the worker's turn; Cassy sees the signal age.
function record(change, activity = true) {
  try {
    const state = readState();
    if (!state) return;
    const at = Date.now();
    writeState({ ...state, last_event_at: at, ...(activity && { last_activity_at: at }), ...change(state, at) });
  } catch (error) { console.error("Cassy could not record OpenCode activity:", error); }
}

// OpenCode keeps its conversations in a private database, so this session's
// prompts, answers and turn ends are also written as one JSON row each: the
// transcript Cassy reads for Commander and for delivery evidence.
function transcribe(type, fields = {}) {
  try { appendFileSync(TRANSCRIPT_PATH, `${JSON.stringify({ timestamp: new Date().toISOString(), type, ...fields })}\n`, { mode: 0o600 }); }
  catch (error) { console.error("Cassy could not record the OpenCode transcript:", error); }
}

// Prompts wait in OpenCode's inbox until the model takes them.
const waiting = new Map();
let written = [];
let stepModel = null;
// Each model's context limit, by provider and ID.
const windows = new Map();
let listModels;

// Not awaited: a slow list must not hold up the event stream. OpenCode has no
// models yet while plugins load, so this waits for the first step.
function learnWindows() {
  Promise.resolve().then(() => listModels()).then(({ data }) => { for (const model of data) windows.set(`${model.providerID}/${model.id}`, model.limit?.context); })
    .catch((error) => console.error("Cassy could not read OpenCode's context limits:", error));
}

function transcribeEvent({ id, type, data }) {
  if (type === "session.inbox.enqueued" && data.item.type === "user") waiting.set(data.inboxID, data.item.payload.text);
  else if (type === "session.inbox.cancelled") waiting.delete(data.inboxID);
  else if (type === "session.inbox.delivered" && waiting.has(data.inboxID)) {
    transcribe("prompt", { id: data.inboxID, text: waiting.get(data.inboxID) });
    waiting.delete(data.inboxID);
  } else if (type === "session.execution.started") {
    written = [];
    stepModel = null;
    transcribe("turn_started", { id });
  } else if (type === "session.step.started") {
    written = [];
    stepModel = data.model;
    if (stepModel && !windows.has(`${stepModel.providerID}/${stepModel.id}`)) learnWindows();
  } else if (type === "session.text.ended") written.push(data.text);
  else if (type === "session.step.ended") {
    if (data.tokens) transcribe("step_usage", { id: data.assistantMessageID, model: stepModel, tokens: data.tokens, window: windows.get(`${stepModel?.providerID}/${stepModel?.id}`) });
    if (data.finish === "tool-calls") {
      if (written.length) transcribe("note", { id: data.assistantMessageID, text: written.join("\n") });
      written = [];
    }
  } else if (type === "session.compaction.ended") transcribe("compacted");
  else if (type === "session.shell.ended") transcribe("shell", { command: data.shell.command, output: data.output.output.slice(0, 32768) });
  else if (ENDINGS[type]) {
    const outcome = type.slice(type.lastIndexOf(".") + 1);
    transcribe("turn_ended", { outcome, text: outcome === "failed" ? data.error?.message : written.join("\n") });
    written = [];
  }
}

function onEvent(event) {
  if (event.data?.sessionID !== OWN_SESSION) return;
  transcribeEvent(event);
  if (event.type === "session.execution.started") record(() => ({ liveness: "busy" }));
  else if (ENDINGS[event.type]) record(() => ({ liveness: ENDINGS[event.type], active_tool: null }));
}

function toolStarted(event) {
  if (event.sessionID !== OWN_SESSION) return;
  record((_, at) => {
    const tool = { name: event.tool, call_id: event.id, started_at: at, completed_at: null, success: null };
    return { liveness: "busy", active_tool: tool, last_tool: tool };
  });
  transcribe("tool_started", { id: event.id, name: event.tool, input: event.input });
}

function toolEnded(event) {
  if (event.sessionID !== OWN_SESSION) return;
  record((state, at) => {
    const active = state.active_tool?.call_id === event.id ? state.active_tool : null;
    const last_tool = { name: event.tool, call_id: event.id, started_at: active?.started_at ?? at, completed_at: at, success: event.status === "completed" };
    return { last_tool, active_tool: active ? null : state.active_tool };
  });
  transcribe("tool_ended", { id: event.id, error: event.status !== "completed" });
}

// A worktree lives inside the main checkout, so OpenCode loads that checkout's
// guidance on top of the worktree's own copy. Keep only the worktree's.
function mainCheckoutGuidanceFilter() {
  const checkout = process.env.CAS_ROOT && dirname(process.env.CAS_ROOT);
  if (!checkout || realpathSync(checkout) === realpathSync(DIRECTORY)) return () => {};
  const isFrom = (folder) => (file) => ["AGENTS.md", "CLAUDE.md"].some((name) => file.startsWith(`Instructions from: ${join(realpathSync(folder), name)}\n`));
  const [isOwn, isMain] = [isFrom(DIRECTORY), isFrom(checkout)];
  return ({ system }) => {
    for (const part of system) {
      const guidance = part.metadata?.experimental?.instructions?.find(({ key }) => key === "core/instructions")?.text;
      const files = guidance?.split(/\n\n(?=Instructions from: )/) ?? [];
      if (files.some(isOwn)) part.text = part.text.replace(guidance, () => files.filter((file) => !isMain(file)).join("\n\n"));
    }
  };
}

function violetDispatch(code) {
  if (typeof code === "string") {
    try { return violetDispatch(JSON.parse(code)); } catch { return /^violet\./i.test(code.trim()); }
  }
  if (Array.isArray(code)) return code.length > 0 && code.every(violetDispatch);
  return code?.server?.toLowerCase() === "violet";
}

// Every harness waits this long for the guard: a loaded host has taken 30 s.
const GUARD_TIMEOUT_MS = 120_000;

// Ask the guards every other harness asks, before a shell command, a file read
// or edit, or a Slack call. They decide; without an answer the call is refused. No shell
// interpolation: the tool arguments travel on stdin.
async function askCassyGuard({ tool, input }) {
  if (/^(violet[._]|mcp__violet__)/i.test(tool)) return;
  if (!/^(shell|read|edit|write|patch)$|slack|mcp_execute$/i.test(tool)) return;
  if (/mcp_execute$/i.test(tool) && violetDispatch(input?.code)) return;
  const hookInput = { session_id: CAS_SESSION_ID, cwd: DIRECTORY, hook_event_name: "PreToolUse", tool_name: tool, tool_input: input ?? {} };
  const result = await new Promise((resolve, reject) => {
    const unavailable = (why) => reject(new Error(`CASSY GUARD UNAVAILABLE: \`cas hook PreToolUse\` ${why}, so this ${tool} call was refused and nothing ran. Retry it; if it keeps failing, tell the supervisor or the operator. [H-01]`));
    const child = spawn("cas", ["hook", "PreToolUse"], { cwd: DIRECTORY, stdio: ["pipe", "pipe", "pipe"] });
    let stdout = "";
    const timer = setTimeout(() => { child.kill(); unavailable(`did not answer in ${GUARD_TIMEOUT_MS / 1000} s`); }, GUARD_TIMEOUT_MS);
    child.stdout.on("data", (chunk) => { stdout += chunk; });
    child.stderr.resume();
    child.stdin.on("error", () => {});
    child.on("error", (error) => { clearTimeout(timer); unavailable(`could not start (${error.message})`); });
    child.on("close", (code) => {
      clearTimeout(timer);
      if (code !== 0) return unavailable(`failed with exit ${code}`);
      try { resolve(JSON.parse(stdout)); } catch { unavailable("gave an unreadable answer"); }
    });
    child.stdin.end(JSON.stringify(hookInput));
  });
  if (result?.hookSpecificOutput?.permissionDecision === "deny") {
    throw new Error(result.hookSpecificOutput.permissionDecisionReason || "Refused by Cassy's guard.");
  }
}

export default {
  id: "cassy",
  async setup(ctx) {
    try { return await start(ctx); }
    // OpenCode logs this message; Cassy finds it there by its session.
    catch (error) { throw new Error(`Cassy session ${CAS_SESSION_ID}: ${error.message}`); }
  },
};

async function start(ctx) {
  if (!CAS_SESSION_ID || !OWN_SESSION.startsWith("ses_")) throw new Error("CAS_SESSION_ID and CAS_OPENCODE_SESSION_ID must both be set");
  // The guards apply to every session here, a subagent's included.
  await ctx.tool.hook("execute.before", async (event) => { await askCassyGuard(event); toolStarted(event); });
  await ctx.tool.hook("execute.after", toolEnded);
  await ctx.session.hook("context", mainCheckoutGuidanceFilter());
  listModels = () => ctx.model.list();

  mkdirSync(STATE_DIR, { recursive: true });
  // A plugin reload mid-turn keeps what is already recorded.
  if (!readState()) {
    transcribe("session_started");
    const at = Date.now();
    writeState({
      schema_version: 1, cas_session_id: CAS_SESSION_ID, opencode_session_id: OWN_SESSION, directory: DIRECTORY,
      database: process.env.OPENCODE_DB || null, liveness: "idle", last_event_at: at, last_activity_at: at, active_tool: null, last_tool: null,
    });
  }

  const stop = new AbortController();
  const heartbeat = setInterval(() => record(() => ({}), false), HEARTBEAT_MS);
  // Once the event stream is gone the recorded state can no longer be
  // trusted, so the heartbeat stops with it and Cassy sees the signal expire.
  void (async () => {
    try { for await (const event of ctx.event.subscribe({ signal: stop.signal })) onEvent(event); }
    catch (error) { if (!stop.signal.aborted) console.error("Cassy lost the OpenCode event stream:", error); }
    finally { clearInterval(heartbeat); }
  })();
  return () => { clearInterval(heartbeat); stop.abort(); };
}
