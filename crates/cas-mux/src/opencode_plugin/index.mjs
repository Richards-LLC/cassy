// Cassy's OpenCode 2.x plugin: records what this worker's own session does and
// asks Cassy's guards before its tools run. OpenCode runs it inside the worker's private server.
import { spawn } from "node:child_process";
import { appendFileSync, mkdirSync, readFileSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const CAS_SESSION_ID = process.env.CAS_SESSION_ID || "";
// The launcher picks this id and also passes it as `--session`, so no other
// session on the server (a subagent, a second one) can be taken for the worker.
// Over ACP the server names the session instead, and the pane host writes that
// name to a file before the first prompt.
const LAUNCH_SESSION = process.env.CAS_OPENCODE_SESSION_ID || "";
const OVER_ACP = process.env.CAS_OPENCODE_TRANSPORT === "acp";
const DIRECTORY = process.env.PWD || process.cwd();
const STATE_DIR = join(process.env.CAS_ROOT || join(DIRECTORY, ".cas"), "opencode", "sessions");
const STATE_PATH = join(STATE_DIR, `${CAS_SESSION_ID}.json`);
const TRANSCRIPT_PATH = join(STATE_DIR, `${CAS_SESSION_ID}.jsonl`);
// Well inside Cassy's 30-second signal window, so a long turn or a quiet
// worker stays a fresh signal for as long as this plugin is really running.
const HEARTBEAT_MS = 10_000;
const ACP_SESSION_PATH = join(STATE_DIR, `${CAS_SESSION_ID}.acp-session`);
// Kept outside the module, so a plugin reload still knows it.
const SWITCHED = Symbol.for("cassy.opencode.session");
function ownSession() {
  if (!OVER_ACP) return globalThis[SWITCHED] ?? LAUNCH_SESSION;
  try { return readFileSync(ACP_SESSION_PATH, "utf8").trim(); } catch { return ""; }
}
// Commander's model pick arrives in the first file and is answered in the second.
const RELOAD_REQUEST_PATH = join(STATE_DIR, `${CAS_SESSION_ID}.reload-request.json`);
const MODEL_REQUEST_PATH = join(STATE_DIR, `${CAS_SESSION_ID}.model-request.json`);
const MODEL_ANSWER_PATH = join(STATE_DIR, `${CAS_SESSION_ID}.model-answer.json`);
const MODEL_POLL_MS = 500;
const MODEL_SERVER_TIMEOUT_MS = 2_000;

const ENDINGS = {
  "session.execution.succeeded": "idle",
  "session.execution.interrupted": "idle",
  "session.execution.failed": "error",
  "session.deleted": "deleted",
};

function readJson(path) {
  try { return JSON.parse(readFileSync(path, "utf8")); } catch { return null; }
}
const readState = () => readJson(STATE_PATH);

function writeJson(path, value) {
  const temp = `${path}.tmp-${process.pid}`;
  writeFileSync(temp, `${JSON.stringify(value, null, 2)}\n`, { mode: 0o600 });
  renameSync(temp, path);
}
// Synchronous, so two callbacks cannot interleave a read and a write.
const writeState = (state) => writeJson(STATE_PATH, state);

// A missed write must never fail the worker's turn; Cassy sees the signal age.
function record(change, activity = true) {
  try {
    const state = readState();
    if (!state) return;
    const at = Date.now();
    writeState({ ...state, last_event_at: at, ...(activity && { last_activity_at: at }), ...change(state, at), ...(OVER_ACP && { opencode_session_id: ownSession() || null }) });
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
// An answer OpenCode has finished but not ended the turn for: a prompt that
// arrives in time joins that turn and is answered next.
let answer = null;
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
    if (answer !== null) {
      transcribe("turn_ended", { outcome: "succeeded", text: answer });
      transcribe("turn_started", { id });
      answer = null;
      written = [];
    }
    transcribe("prompt", { id: data.inboxID, text: waiting.get(data.inboxID) });
    waiting.delete(data.inboxID);
  } else if (type === "session.execution.started") {
    written = [];
    answer = null;
    stepModel = null;
    transcribe("turn_started", { id });
  } else if (type === "session.step.started") {
    written = [];
    answer = null;
    stepModel = data.model;
    if (stepModel && !windows.has(`${stepModel.providerID}/${stepModel.id}`)) learnWindows();
  } else if (type === "session.text.ended") written.push(data.text);
  else if (type === "session.step.ended") {
    if (data.tokens) transcribe("step_usage", { id: data.assistantMessageID, model: stepModel, tokens: data.tokens, window: windows.get(`${stepModel?.providerID}/${stepModel?.id}`) });
    if (data.finish === "tool-calls") {
      if (written.length) transcribe("note", { id: data.assistantMessageID, text: written.join("\n") });
      written = [];
    } else if (data.finish === "stop" && written.length) answer = written.join("\n");
  } else if (type === "session.compaction.ended") transcribe("compacted");
  else if (type === "session.shell.ended") transcribe("shell", { command: data.shell.command, output: data.output.output.slice(0, 32768) });
  else if (ENDINGS[type]) {
    const outcome = answer === null ? type.slice(type.lastIndexOf(".") + 1) : "succeeded";
    transcribe("turn_ended", { outcome, text: outcome === "failed" ? data.error?.message : written.join("\n") });
    written = [];
  }
}

// On a private PTY server /clear creates a root conversation when the
// operator submits the first message. Creation alone can also come from a
// tool. Follow the user inbox event, even if the old tool is still running.
const newRoots = new Set();
function followNewConversation({ type, data }) {
  if (OVER_ACP || !data?.sessionID || data.sessionID === ownSession()) return;
  if (type === "session.created" && !data.parentID) newRoots.add(data.sessionID);
  if (type === "session.execution.started" || type === "session.deleted") newRoots.delete(data.sessionID);
  if (type !== "session.inbox.enqueued" || data.item.type !== "user" || !newRoots.has(data.sessionID)) return;
  newRoots.clear();
  globalThis[SWITCHED] = data.sessionID;
  resetConversation();
}

function resetConversation() {
  waiting.clear();
  written = [];
  answer = null;
  stepModel = null;
  record(() => ({ opencode_session_id: ownSession(), liveness: "idle", active_tool: null }));
}

// The pane host opened its session, or another one after `/clear`.
function followAcpSession() {
  if (OVER_ACP && (readState()?.opencode_session_id ?? "") !== ownSession()) resetConversation();
}

function onEvent(event, models) {
  followAcpSession();
  followNewConversation(event);
  if (event.data?.sessionID !== ownSession()) return;
  if (event.type === "session.model.selected") models.onSelected(event.data.model).catch((error) => console.error("Cassy could not keep the chosen OpenCode model:", error));
  transcribeEvent(event);
  if (event.type === "session.execution.started") record(() => ({ liveness: "busy" }));
  else if (ENDINGS[event.type]) record(() => ({ liveness: ENDINGS[event.type], active_tool: null }));
}

function toolStarted(event) {
  if (event.sessionID !== ownSession()) return;
  record((_, at) => {
    const tool = { name: event.tool, call_id: event.id, started_at: at, completed_at: null, success: null };
    return { liveness: "busy", active_tool: tool, last_tool: tool };
  });
  transcribe("tool_started", { id: event.id, name: event.tool, input: event.input });
}

function toolEnded(event) {
  if (event.sessionID !== ownSession()) return;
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
  if (!/^(shell|read|edit|write|patch|webfetch|websearch)$|slack|mcp_execute$/i.test(tool)) return;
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
  return [result?.hookSpecificOutput?.additionalContext, result?.systemMessage].filter(Boolean).join("\n\n");
}

// A guard that only warns lets the call run. OpenCode shows the model nothing
// of a hook but the tool's result, so the warning is added to that.
const warnings = new Map();
const callKey = (event) => `${event.sessionID}/${event.id}`;
function forwardWarning(event) {
  const warning = warnings.get(callKey(event));
  warnings.delete(callKey(event));
  // A failed call's text is OpenCode's own error, which a hook cannot change.
  if (!warning || event.status !== "completed") return;
  event.result = { ...event.result, content: [...(event.result?.content ?? []), { type: "text", text: warning }] };
}

// A supervisor sees an operator message only between steps, and a model has
// asked to wait 600 s. Past this wait OpenCode moves a foreground command to
// the background and wakes the session when it ends.
const SUPERVISOR_FOREGROUND_MS = 15_000;
function capSupervisorShell(event) {
  if (process.env.CAS_AGENT_ROLE !== "supervisor" || event.sessionID !== ownSession()) return;
  if (event.tool !== "shell" || event.input?.background === true) return;
  event.input = { ...event.input, timeout: Math.min(event.input?.timeout || SUPERVISOR_FOREGROUND_MS, SUPERVISOR_FOREGROUND_MS) };
}

const modelName = (model) => (model ? `${model.providerID}/${model.id}` : undefined);
// A server's own model name may hold more slashes.
function parseModel(name) {
  const slash = name.indexOf("/");
  return { providerID: name.slice(0, slash), id: name.slice(slash + 1) };
}

// Every address OpenCode could send this model's requests to.
function modelAddresses(editor, { providerID, id, variant }) {
  const model = editor.get(providerID, id);
  const base = model?.settings?.baseURL ?? editor.provider.get(providerID)?.provider.settings?.baseURL;
  const variants = model?.variants ?? [];
  const selected = variants.find((entry) => entry.id === variant);
  return [selected?.settings?.baseURL ?? base, base, ...variants.map((entry) => entry.settings?.baseURL).filter(Boolean)];
}

function onThisMachine(address) {
  try { return /^(localhost|127(\.\d+){3}|\[::1\])$/.test(new URL(address).hostname); } catch { return false; }
}

// The launch turns off every model but its own, because OpenCode answers a
// missing model with another one, possibly a hosted one. A pick moves that one
// open place. OpenCode applies edits in the order they were registered and its
// own config last, so each edit is registered anew to come after the config.
function modelSwitcher(ctx) {
  let chosen = null;
  let edits = [];
  let working = false;
  let checkAt = 0;
  // What a server said of a model that OpenCode's settings leave out: without it OpenCode assumes 200,000 tokens.
  const contexts = new Map();

  const drop = async (old) => { for (const edit of old) await edit.dispose(); };
  const session = async () => {
    const found = await ctx.session.get({ sessionID: ownSession() });
    return found.data ?? found;
  };
  // A session that has not moved yet may leave its model to the launch, which turned on that one alone.
  async function current() {
    const held = (await session()).model;
    if (held) return held;
    const { data } = await ctx.model.list();
    return data.length === 1 ? data[0] : undefined;
  }
  const isBusy = () => readState()?.liveness === "busy";

  // Offer `model` beside the current one; `settle` then turns the others off.
  async function offer(model) {
    const rule = { alone: false, addresses: [], serverID: model.id };
    const edit = await ctx.model.transform((editor) => {
      rule.addresses = modelAddresses(editor, model);
      if (!rule.addresses.every(onThisMachine)) return;
      const context = !editor.get(model.providerID, model.id) && contexts.get(modelName(model));
      editor.update(model.providerID, model.id, (info) => {
        info.enabled = true;
        rule.serverID = info.modelID ?? model.id;
        if (context) info.limit = { ...info.limit, context };
      });
      if (!rule.alone) return;
      for (const other of editor.list()) {
        if (other.enabled && modelName(other) !== modelName(model)) editor.update(other.providerID, other.id, (info) => { info.enabled = false; });
      }
    });
    return { rule, edit };
  }

  async function settle(model, { rule, edit }) {
    // The title and role agents name the model the session started with.
    const agents = await ctx.agent.transform((editor) => {
      for (const { id, model: named } of editor.list()) {
        if (named && (modelName(named) !== modelName(model) || named.variant !== model.variant)) editor.update(id, (agent) => { agent.model = { ...model }; });
      }
    });
    rule.alone = true;
    await ctx.model.reload();
    await drop(edits.splice(0, edits.length, edit, agents));
  }

  async function checkServed({ addresses, serverID }, name) {
    if (!addresses.every(onThisMachine)) throw new Error(`${name} is not served from this machine`);
    // Probe the selected variant's effective address after checking every route.
    let served;
    try {
      const response = await fetch(`${addresses[0].replace(/\/+$/, "")}/models`, { redirect: "error", signal: AbortSignal.timeout(MODEL_SERVER_TIMEOUT_MS) });
      served = (await response.json()).data;
    } catch { throw new Error(`the server for ${name} did not list its models`); }
    const found = served.find((model) => model.id === serverID);
    if (!found) throw new Error(`${name} is no longer loaded`);
    if (found.type?.startsWith?.("embedding")) throw new Error(`${name} is not a chat model`);
    contexts.set(name, found.max_model_len ?? found.meta?.n_ctx);
  }

  async function pick({ model: name, variant, expires_at }) {
    if (Date.now() > expires_at) throw new Error("the request arrived too late");
    if (isBusy()) throw new Error("a turn is running");
    const previous = await current();
    if (modelName(previous) === name && (!variant || (previous.variant ?? "default") === variant)) {
      throw new Error(`this session already uses ${name}${variant ? ` · ${variant}` : ""}`);
    }
    const model = parseModel(name);
    if (variant) model.variant = variant;
    const offered = await offer(model);
    const before = chosen;
    try {
      await checkServed(offered.rule, name);
      // `switchModel` takes any name; a turn runs only a chat model from this list.
      const listed = (await ctx.model.list()).data.find((other) => modelName(other) === name);
      if (!listed) throw new Error(`${name} is not a chat model OpenCode can run`);
      if (variant && !(listed.variants?.length && (variant === "default" || listed.variants.some((entry) => entry.id === variant)))) {
        throw new Error(`${name} does not offer the ${variant} variant`);
      }
      if (isBusy()) throw new Error("a turn started first");
      chosen = model;
      await ctx.session.switchModel({ sessionID: ownSession(), model });
      const now = (await session()).model;
      if (modelName(now) !== name || (variant && (now.variant ?? "default") !== variant)) {
        throw new Error(`OpenCode did not confirm ${name}${variant ? ` · ${variant}` : ""}`);
      }
      chosen = { ...model, variant: now.variant ?? variant };
    } catch (error) {
      chosen = before;
      await offered.edit.dispose();
      throw error;
    }
    try { await settle(model, offered); }
    catch (error) { console.error("Cassy could not turn off the earlier OpenCode model:", error); }
  }

  async function answer(request) {
    let refused;
    try { await pick(request); } catch (error) { refused = error.message; }
    writeJson(MODEL_ANSWER_PATH, { id: request.id, model: request.model, switched: !refused, detail: refused ?? "", active: modelName(chosen) ?? null, active_variant: chosen?.variant });
  }

  // A reload of OpenCode's config or of this plugin puts the launch's own model back.
  async function keepChosen() {
    checkAt = Date.now() + HEARTBEAT_MS;
    const { data } = await ctx.model.list();
    if (data.length === 1 && modelName(data[0]) === modelName(chosen)) return;
    await settle(chosen, await offer(chosen));
  }

  const saved = readJson(MODEL_ANSWER_PATH);
  if (saved?.active) chosen = { ...parseModel(saved.active), variant: saved.active_variant };
  return {
    async tick() {
      if (working) return;
      working = true;
      try {
        const request = readJson(MODEL_REQUEST_PATH);
        if (request) {
          rmSync(MODEL_REQUEST_PATH, { force: true });
          await answer(request);
        } else if (chosen && Date.now() >= checkAt) await keepChosen();
      } catch (error) { console.error("Cassy could not set the OpenCode model:", error); }
      finally { working = false; }
    },
    // The screen sends the model it last showed with a prompt, which can undo a switch made just before.
    async onSelected(model) {
      if (chosen && (modelName(model) !== modelName(chosen) || (chosen.variant && model.variant !== chosen.variant))) await ctx.session.switchModel({ sessionID: ownSession(), model: chosen });
    },
  };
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
  if (!CAS_SESSION_ID || !LAUNCH_SESSION.startsWith("ses_")) throw new Error("CAS_SESSION_ID and CAS_OPENCODE_SESSION_ID must both be set");
  // The guards apply to every session here, a subagent's included.
  await ctx.tool.hook("execute.before", async (event) => {
    const warning = await askCassyGuard(event);
    if (warning) warnings.set(callKey(event), warning);
    capSupervisorShell(event);
    toolStarted(event);
  });
  await ctx.tool.hook("execute.after", (event) => { forwardWarning(event); toolEnded(event); });
  await ctx.session.hook("context", mainCheckoutGuidanceFilter());
  listModels = () => ctx.model.list();

  mkdirSync(STATE_DIR, { recursive: true });
  // A plugin reload mid-turn keeps what is already recorded.
  const existing = readState();
  if (existing) {
    writeState({ ...existing, reload_supported: true });
  } else {
    transcribe("session_started");
    const at = Date.now();
    writeState({
      schema_version: 1, reload_supported: true, cas_session_id: CAS_SESSION_ID, opencode_session_id: ownSession() || (OVER_ACP ? null : LAUNCH_SESSION), directory: DIRECTORY,
      database: process.env.OPENCODE_DB || null, liveness: "idle", last_event_at: at, last_activity_at: at, active_tool: null, last_tool: null,
    });
  }

  const stop = new AbortController();
  const heartbeat = setInterval(() => record(() => ({}), false), HEARTBEAT_MS);
  const models = modelSwitcher(ctx);
  let reconnecting = false;
  async function reconnectIfRequested() {
    if (reconnecting) return;
    const expires = readJson(RELOAD_REQUEST_PATH);
    if (expires === null) return;
    reconnecting = true;
    try {
      rmSync(RELOAD_REQUEST_PATH, { force: true });
      if (Date.now() > expires) return;
      // Withdraw only Cassy, then restore its original server configuration.
      const edit = await ctx.mcp.transform(editor => editor.remove("cas"));
      try { await ctx.mcp.reload(); }
      finally { await edit.dispose(); await ctx.mcp.reload(); }
    } catch (error) { console.error("Cassy could not reconnect its OpenCode MCP server:", error); }
    finally { reconnecting = false; }
  }
  const modelPoll = setInterval(() => { followAcpSession(); void reconnectIfRequested(); void models.tick(); }, MODEL_POLL_MS);
  // Once the event stream is gone the recorded state can no longer be
  // trusted, so the heartbeat stops with it and Cassy sees the signal expire.
  void (async () => {
    try { for await (const event of ctx.event.subscribe({ signal: stop.signal })) onEvent(event, models); }
    catch (error) { if (!stop.signal.aborted) console.error("Cassy lost the OpenCode event stream:", error); }
    finally { clearInterval(heartbeat); clearInterval(modelPoll); }
  })();
  return () => { clearInterval(heartbeat); clearInterval(modelPoll); stop.abort(); };
}
