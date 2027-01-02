#!/usr/bin/env node
// Exercise the shipped OpenCode plugin source with a fixture hook executable.
import assert from 'node:assert/strict';
import { after, mock, test } from 'node:test';
import { mkdtemp, mkdir, readFile, realpath, rename, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const root = await mkdtemp(join(tmpdir(), 'cas-slack-policy-'));
const bin = join(root, 'bin');
await mkdir(bin);
const captured = join(root, 'input.json');
const stub = `#!${process.execPath}
import { writeFileSync } from 'node:fs';
let input = '';
for await (const chunk of process.stdin) input += chunk;
writeFileSync(process.env.CASSY_TEST_CAPTURE, input);
if (process.env.CASSY_TEST_DECISION === 'error') process.exit(1);
if (process.env.CASSY_TEST_DECISION === 'hang') await new Promise((resolve) => setTimeout(resolve, 60_000));
if (process.env.CASSY_TEST_DECISION === 'invalid') { console.log('not-json'); process.exit(0); }
if (process.env.CASSY_TEST_DECISION === 'deny') console.log(JSON.stringify({hookSpecificOutput:{permissionDecision:'deny', permissionDecisionReason:'Use violet.violet_post and the violet skill; reads use violet.violet_read [H-06]'}}));
else if (process.env.CASSY_TEST_DECISION === 'warn') console.log(JSON.stringify({hookSpecificOutput:{additionalContext:'Warning only, the call proceeds: long call [H-49]'}, systemMessage:'override noted'}));
else console.log('{}');
`;
// Node treats the extensionless executable as CommonJS; use a CJS wrapper.
await writeFile(join(bin, 'hook.mjs'), stub.split('\n').slice(1).join('\n'));
await writeFile(join(bin, 'cas'), `#!${process.execPath}\nimport('file://' + __dirname + '/hook.mjs');\n`, { mode: 0o755 });
const previous = Object.fromEntries(['PATH', 'CAS_SESSION_ID', 'CAS_OPENCODE_SESSION_ID', 'CAS_ROOT', 'PWD', 'CASSY_TEST_DECISION', 'CASSY_TEST_CAPTURE', 'CAS_AGENT_ROLE'].map((key) => [key, process.env[key]]));
process.env.PATH = bin;
process.env.CAS_SESSION_ID = 'opencode-test';
process.env.CAS_OPENCODE_SESSION_ID = 'ses_own';
process.env.CAS_ROOT = join(root, '.cas');
process.env.PWD = join(root, '.cas/worktrees/one');
await mkdir(process.env.PWD, { recursive: true });
process.env.CASSY_TEST_CAPTURE = captured;
process.env.CAS_AGENT_ROLE = 'worker';
const { default: plugin } = await import('../crates/cas-mux/src/opencode_plugin/index.mjs');
// OpenCode 2.x's plugin context: tool hooks by name, and one event stream for
// every session on the server.
const hooks = {};
let deliver;
let handled;
// OpenCode rebuilds its models by running every registered edit in order, its
// own config's after the plugins', and answers with the enabled ones.
const catalog = { edits: [], models: [], agents: [], session: { providerID: 'local', id: 'stand-in' }, switched: [] };
const offeredModels = () => catalog.models.filter((model) => model.enabled).map((model) => `${model.providerID}/${model.id}`);
function rebuild() {
  const settings = { local: { baseURL: 'http://127.0.0.1:9/v1' }, hosted: { baseURL: 'https://models.example/v1' } };
  catalog.models = [['local', 'stand-in'], ['local', 'second'], ['local', 'embed'], ['hosted', 'big']].map(([providerID, id]) => ({ providerID, id, type: id === 'embed' ? 'embedding' : 'chat', enabled: id === 'stand-in', variants: id === 'second' ? [{ id: 'medium', settings: { baseURL: 'http://localhost:10/v1', reasoningEffort: 'medium' } }] : [], limit: { context: 100000, output: 8000 } }));
  catalog.agents = [{ id: 'title', model: { providerID: 'local', id: 'stand-in', variant: 'high' } }, { id: 'plan' }];
  const find = (providerID, id) => catalog.models.find((model) => model.providerID === providerID && model.id === id);
  const editors = {
    model: {
      list: () => catalog.models, get: find, provider: { get: (id) => settings[id] && { provider: { settings: settings[id] } } },
      update(providerID, id, change) {
        if (!find(providerID, id)) catalog.models.push({ providerID, id, type: 'chat', enabled: true, variants: [] });
        change(find(providerID, id));
      },
    },
    agent: { list: () => catalog.agents, update: (id, change) => change(catalog.agents.find((agent) => agent.id === id)) },
  };
  for (const { domain, change } of catalog.edits) change(editors[domain]);
}
const transform = (domain) => async (change) => {
  const edit = { domain, change };
  catalog.edits.push(edit);
  rebuild();
  return { dispose: async () => { catalog.edits = catalog.edits.filter((other) => other !== edit); rebuild(); } };
};
rebuild();
const servers = new Map([['cas', ['cas', 'serve']], ['other', ['other']]]);
const reloads = [];
const stop = await plugin.setup({
  mcp: {
    async transform(edit) {
      const saved = new Map(servers);
      edit({ remove: name => servers.delete(name) });
      return { dispose: async () => { for (const [name, config] of saved) servers.set(name, config); } };
    },
    async reload() { reloads.push([...servers.keys()].sort()); },
  },
  tool: { hook: async (name, callback) => { hooks[name] = callback; } },
  session: {
    hook: async (name, callback) => { hooks[name] = callback; },
    get: async () => ({ model: catalog.session }),
    switchModel: async ({ sessionID, model }) => { catalog.session = model; catalog.switched.push(`${sessionID} ${model.providerID}/${model.id}`); },
  },
  model: { list: async () => ({ data: catalog.models.filter((model) => model.enabled && model.type === 'chat') }), transform: transform('model'), reload: async () => rebuild() },
  agent: { transform: transform('agent') },
  event: { async *subscribe() {
    for (;;) {
      const event = await new Promise((resolve) => { deliver = resolve; handled?.(); });
      yield event;
    }
  } },
});
const send = (type, sessionID, data = {}) => new Promise((resolve) => { handled = resolve; deliver({ type, data: { sessionID, ...data } }); });
const before = (tool, input = {}, sessionID = 'ses_own', id = 'call_1') => hooks['execute.before']({ tool, sessionID, id, input });
const state = async () => JSON.parse(await readFile(join(root, '.cas/opencode/sessions/opencode-test.json'), 'utf8'));
after(async () => {
  stop();
  for (const [key, value] of Object.entries(previous)) {
    if (value === undefined) delete process.env[key]; else process.env[key] = value;
  }
  await rm(root, { recursive: true, force: true });
});

test('reconnect removes only cas and restores its tools in the same conversation', async () => {
  const request = join(root, '.cas/opencode/sessions/opencode-test.reload-request.json');
  const { opencode_session_id: session, reload_supported } = await state();
  assert.equal(reload_supported, true);
  await writeFile(request, JSON.stringify(Date.now() + 10000));
  for (let n = 0; n < 100 && reloads.length < 2; n++) await new Promise(resolve => setTimeout(resolve, 25));
  assert.deepEqual(reloads, [['other'], ['cas', 'other']]);
  assert.deepEqual(servers.get('cas'), ['cas', 'serve']);
  assert.equal((await state()).opencode_session_id, session);
});
test('records busy, idle and tools of its own session only', async () => {
  assert.equal((await state()).opencode_session_id, 'ses_own');
  assert.equal((await state()).liveness, 'idle');
  await send('session.execution.started', 'ses_child');
  await before('shell', {}, 'ses_child');
  assert.equal((await state()).liveness, 'idle');
  assert.equal((await state()).last_tool, null);
  await send('session.execution.started', 'ses_own');
  await before('shell');
  assert.equal((await state()).liveness, 'busy');
  assert.equal((await state()).active_tool.name, 'shell');
  hooks['execute.after']({ tool: 'shell', sessionID: 'ses_own', id: 'call_1', status: 'error' });
  await send('session.execution.succeeded', 'ses_child');
  assert.equal((await state()).liveness, 'busy');
  await send('session.execution.succeeded', 'ses_own');
  const idle = await state();
  assert.equal(idle.liveness, 'idle');
  assert.equal(idle.active_tool, null);
  assert.equal(idle.last_tool.success, false);
});
test('transcribes prompts, usage, notes, tools and turn ends of its own session', async () => {
  const file = join(root, '.cas/opencode/sessions/opencode-test.jsonl');
  assert.match(await readFile(file, 'utf8'), /"session_started"/);
  await rm(file);
  const own = (type, data) => send(`session.${type}`, 'ses_own', data);
  const enqueue = (inboxID, text) => own('inbox.enqueued', { inboxID, item: { type: 'user', payload: { text } } });
  await enqueue('msg_1', 'look');
  await enqueue('msg_2', 'withdrawn');
  await own('inbox.cancelled', { inboxID: 'msg_2' });
  await own('execution.started');
  await own('inbox.delivered', { inboxID: 'msg_1' });
  await send('session.text.ended', 'ses_child', { text: 'a subagent speaking' });
  const model = { providerID: 'local', id: 'stand-in', variant: 'high' };
  const tokens = { input: 70, output: 15, reasoning: 5, cache: { read: 20, write: 10 } };
  await own('step.started', { model });
  await own('text.ended', { text: 'Checking.' });
  await before('shell', { command: 'ls' }, 'ses_own', 'call_2');
  hooks['execute.after']({ tool: 'shell', sessionID: 'ses_own', id: 'call_2', status: 'completed' });
  await send('session.step.ended', 'ses_child', { assistantMessageID: 'msg_child', tokens });
  await own('step.ended', { assistantMessageID: 'msg_a', finish: 'tool-calls', tokens });
  await own('step.started');
  await own('text.ended', { text: 'Done.' });
  await own('step.ended', { assistantMessageID: 'msg_b', finish: 'stop' });
  // This prompt joins the turn just answered, and is then interrupted.
  await enqueue('msg_3', 'and this');
  await own('inbox.delivered', { inboxID: 'msg_3' });
  await own('step.started');
  await own('execution.interrupted');
  await own('execution.started');
  await own('execution.failed', { error: { type: 'provider', message: 'no credit' } });
  await own('shell.ended', { shell: { command: 'echo hi' }, output: { output: 'hi\n', cursor: 3, size: 3, truncated: false } });
  const rows = (await readFile(file, 'utf8')).trim().split('\n').map((line) => JSON.parse(line));
  assert.ok(rows.every((row) => !Number.isNaN(Date.parse(row.timestamp))));
  assert.deepEqual(rows.map(({ timestamp, ...row }) => row), [
    { type: 'turn_started' },
    { type: 'prompt', id: 'msg_1', text: 'look' },
    { type: 'tool_started', id: 'call_2', name: 'shell', input: { command: 'ls' } },
    { type: 'tool_ended', id: 'call_2', error: false },
    { type: 'step_usage', id: 'msg_a', model, tokens, window: 100000 },
    { type: 'note', id: 'msg_a', text: 'Checking.' },
    { type: 'turn_ended', outcome: 'succeeded', text: 'Done.' },
    { type: 'turn_started' },
    { type: 'prompt', id: 'msg_3', text: 'and this' },
    { type: 'turn_ended', outcome: 'interrupted', text: '' },
    { type: 'turn_started' },
    { type: 'turn_ended', outcome: 'failed', text: 'no credit' },
    { type: 'shell', command: 'echo hi', output: 'hi\n' },
  ]);
});
test('follows a new conversation opened on the pane, not one a subagent or a tool opens', async () => {
  const own = async () => (await state()).opencode_session_id;
  const prompt = (session, text) => send('session.inbox.enqueued', session, { inboxID: text, item: { type: 'user', payload: { text } } });
  const transcript = async () => (await readFile(join(root, '.cas/opencode/sessions/opencode-test.jsonl'), 'utf8')).trim().split('\n').map(JSON.parse);
  await send('session.created', 'ses_sub', { parentID: 'ses_own' });
  await prompt('ses_sub', 'child');
  await before('shell', {}, 'ses_own', 'call_3');
  await send('session.created', 'ses_tool');
  await send('session.execution.started', 'ses_tool');
  assert.equal(await own(), 'ses_own');
  await send('session.created', 'ses_new');
  await prompt('ses_new', 'typed');
  assert.equal(await own(), 'ses_new');
  assert.equal((await state()).active_tool, null);
  for (const text of ['typed', 'relayed']) {
    if (text === 'relayed') await prompt('ses_new', text);
    await send('session.execution.started', 'ses_new');
    if (text === 'typed') {
      hooks['execute.after']({ tool: 'shell', sessionID: 'ses_own', id: 'call_3', status: 'completed' });
      await send('session.execution.succeeded', 'ses_own');
    }
    assert.equal((await state()).liveness, 'busy');
    await send('session.inbox.delivered', 'ses_new', { inboxID: text });
    await send('session.text.ended', 'ses_new', { text: text + ' reply' });
    await send('session.execution.succeeded', 'ses_new');
    assert.deepEqual((await transcript()).slice(-2).map(row => [row.type, row.text]), [['prompt', text], ['turn_ended', text + ' reply']]);
  }
  await send('session.created', 'ses_own');
  await prompt('ses_own', 'back');
});
test('over ACP the recorded session is the one the server opened, never the launch id', async () => {
  const sessions = join(root, '.cas/opencode/sessions');
  Object.assign(process.env, { CAS_SESSION_ID: 'opencode-acp', CAS_OPENCODE_TRANSPORT: 'acp' });
  const { default: overAcp } = await import('../crates/cas-mux/src/opencode_plugin/index.mjs?acp');
  process.env.CAS_SESSION_ID = 'opencode-test';
  delete process.env.CAS_OPENCODE_TRANSPORT;
  const idle = async () => {};
  const end = await overAcp.setup({
    tool: { hook: idle }, session: { hook: idle }, model: { list: async () => ({ data: [] }) },
    event: { subscribe: async function* () { await new Promise(() => {}); } },
  });
  const recorded = async () => JSON.parse(await readFile(join(sessions, 'opencode-acp.json'), 'utf8')).opencode_session_id;
  assert.equal(await recorded(), null);
  for (const opened of ['ses_first', 'ses_after_clear']) {
    await writeFile(join(sessions, 'opencode-acp.acp-session'), opened);
    for (let wait = 0; wait < 100 && await recorded() !== opened; wait++) await new Promise((resolve) => setTimeout(resolve, 50));
    assert.equal(await recorded(), opened);
  }
  end();
});
test("a model pick switches this session to a loaded local model, and a refused one leaves it alone", async () => {
  const sessions = join(root, '.cas/opencode/sessions');
  const [request, answer] = ['request', 'answer'].map((kind) => join(sessions, `opencode-test.model-${kind}.json`));
  const loaded = ['stand-in', 'second', 'embed', 'org/Third Model'];
  const asked = [];
  mock.method(globalThis, 'fetch', async (url) => { asked.push(url); return Response.json({ data: loaded.map((id) => ({ id, max_model_len: 32768 })) }); });
  let picks = 0;
  const pick = async (model, expires_at = Date.now() + 5_000, variant) => {
    const id = `pick-${picks += 1}`;
    await writeFile(`${request}.new`, JSON.stringify({ id, model, variant, expires_at }));
    await rename(`${request}.new`, request);
    for (;;) {
      const seen = await readFile(answer, 'utf8').then(JSON.parse, () => null);
      if (seen?.id === id) return seen;
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
  };
  const refused = async (model, why, expires_at) => {
    const [before, open] = [catalog.session, offeredModels()];
    const seen = await pick(model, expires_at);
    assert.equal(seen.switched, false);
    assert.match(seen.detail, why);
    assert.deepEqual([catalog.session, offeredModels()], [before, open]);
  };

  await refused('local/stand-in', /already uses/);
  assert.deepEqual(catalog.switched, []);
  assert.deepEqual(await pick('local/second'), { id: 'pick-2', model: 'local/second', switched: true, detail: '', active: 'local/second' });
  assert.deepEqual(asked, ['http://127.0.0.1:9/v1/models']);
  assert.deepEqual(catalog.switched, ['ses_own local/second']);
  assert.deepEqual(offeredModels(), ['local/second']);
  assert.deepEqual(catalog.agents, [{ id: 'title', model: { providerID: 'local', id: 'second' } }, { id: 'plan' }]);

  await refused('local/second', /already uses/);
  await refused('local/embed', /not a chat model/);
  assert.equal(catalog.switched.length, 1);
  loaded.splice(0, 1);
  await refused('local/stand-in', /no longer loaded/);
  await refused('hosted/big', /not served from this machine/);
  await refused('local/org/Third Model', /too late/, Date.now() - 1);
  await send('session.execution.started', 'ses_own');
  await refused('local/org/Third Model', /a turn is running/);
  await send('session.execution.succeeded', 'ses_own');

  // The screen can send its earlier model back with the next prompt.
  catalog.session = { providerID: 'local', id: 'stand-in' };
  await send('session.model.selected', 'ses_own', { model: catalog.session });
  assert.equal(catalog.session.id, 'second');

  const variant = (model, level) => pick(model, undefined, level);
  assert.match((await variant('local/second', 'unknown')).detail, /does not offer/);
  assert.match((await variant('local/org/Third Model', 'medium')).detail, /does not offer/);
  assert.equal(catalog.session.variant, undefined);
  assert.equal((await variant('local/second', 'medium')).active_variant, 'medium');
  assert.equal(asked.at(-1), 'http://localhost:10/v1/models');
  assert.equal(catalog.session.variant, 'medium');
  catalog.session = { providerID: 'local', id: 'second' };
  await send('session.model.selected', 'ses_own', { model: catalog.session });
  assert.equal(catalog.session.variant, 'medium');
  assert.equal((await variant('local/second', 'default')).active_variant, 'default');
  assert.equal((await pick('local/org/Third Model')).switched, true);
  assert.deepEqual(offeredModels(), ['local/org/Third Model']);
  assert.equal(catalog.models.find((model) => model.id === 'org/Third Model').limit.context, 32768);
  mock.restoreAll();
});
test("the main checkout's guidance is dropped only beside the worktree's own", async () => {
  const real = await realpath(root);
  const file = (path, text = 'rules') => `Instructions from: ${path}\n${text}`;
  const [own, main, parent] = [file(`${real}/.cas/worktrees/one/AGENTS.md`), file(`${real}/AGENTS.md`), file('/AGENTS.md')];
  const sent = (...files) => {
    const text = files.join('\n\n');
    const part = { text: `role\n\n${text}\n\ndate`, metadata: { experimental: { instructions: [{ key: 'core/instructions', text }] } } };
    hooks.context({ system: [{ text: 'role' }, part] });
    return part.text;
  };
  assert.equal(sent(own, main, parent), `role\n\n${own}\n\n${parent}\n\ndate`);
  assert.equal(sent(main, parent), `role\n\n${main}\n\n${parent}\n\ndate`);
});
test('denial propagates before the Slack tool can run', async () => {
  process.env.CASSY_TEST_DECISION = 'deny';
  await assert.rejects(before('slack_send_message', { text: 'release note' }), /violet\.violet_post/);
  const input = JSON.parse(await readFile(captured, 'utf8'));
  assert.equal(input.hook_event_name, 'PreToolUse');
  assert.equal(input.tool_name, 'slack_send_message');
  assert.deepEqual(input.tool_input, { text: 'release note' });
});
test('Violet tools bypass unrelated-hook failures', async () => {
  process.env.PATH = join(root, 'absent');
  await before('violet_violet_post');
  await before('violet_violet_read');
  await before('mcp__violet__slack_post');
  await before('cas_mcp_execute', { code: 'violet.violet_post({})' });
  await before('cas_mcp_execute', { code: 'violet.violet_post' });
  await before('cas_mcp_execute', { code: JSON.stringify({ server: 'violet', tool: 'violet_post', args: {} }) });
  process.env.PATH = bin;
});
test('read allowed by the common policy can execute', async () => {
  process.env.CASSY_TEST_DECISION = 'allow';
  await before('slack_read_channel');
});
test('proxy code and arguments travel as JSON, without shell execution', async () => {
  process.env.CASSY_TEST_DECISION = 'deny';
  const code = 'slack.send_message({"text":"$(touch should-never-run)"})';
  await assert.rejects(before('cas_mcp_execute', { code }), /violet\.violet_post/);
  assert.deepEqual(JSON.parse(await readFile(captured, 'utf8')).tool_input, { code });
});
test('hook opt-out and Violet proxy allow decisions are honored', async () => {
  process.env.CASSY_TEST_DECISION = 'allow';
  await before('slack_send_message');
  await before('cas_mcp_execute', { code: 'violet.violet_post({})' });
});
test('shell commands, file access and native web tools are refused with the reason the guard gives', async () => {
  process.env.CASSY_TEST_DECISION = 'deny';
  for (const [tool, input] of [['webfetch', { url: 'https://example.invalid' }], ['websearch', { query: 'weather' }], ['shell', { command: 'git push origin main' }], ['read', { path: '.env' }], ['edit', { path: '.env' }], ['write', { path: '.env' }], ['patch', { patchText: '*** Begin Patch' }]]) {
    await assert.rejects(before(tool, input), /H-06/);
    const asked = JSON.parse(await readFile(captured, 'utf8'));
    assert.deepEqual([asked.tool_name, asked.tool_input, asked.cwd], [tool, input, process.env.PWD]);
  }
});
test('a guard that gives no answer refuses the call and says so', async () => {
  const refused = () => assert.rejects(before('shell', { command: 'ls' }), /H-01/);
  process.env.CASSY_TEST_DECISION = 'invalid';
  await refused();
  process.env.CASSY_TEST_DECISION = 'error';
  await refused();
  process.env.CASSY_TEST_DECISION = 'hang';
  mock.timers.enable({ apis: ['setTimeout'] });
  const late = refused();
  mock.timers.tick(120_000);
  await late;
  mock.timers.reset();
  process.env.PATH = join(root, 'absent');
  await refused();
  process.env.PATH = bin;
});
// #3058: a local supervisor asked for 600 s in the foreground and could not be reached for 163 s.
test("a supervisor's foreground shell wait is capped at 15 s, and a guard's warning reaches the model", async () => {
  process.env.CASSY_TEST_DECISION = 'warn';
  const long = { command: 'npm test', timeout: 600_000 };
  const call = async (input, sessionID = 'ses_own') => {
    const event = { tool: 'shell', sessionID, id: 'call_cap', input };
    await hooks['execute.before'](event);
    return event.input;
  };
  assert.deepEqual(await call(long), long, 'a worker keeps its own wait');
  process.env.CAS_AGENT_ROLE = 'supervisor';
  assert.deepEqual(await call(long, 'ses_child'), long, 'a subagent does not hold the pane');
  assert.deepEqual(await call({ ...long, background: true }), { ...long, background: true });
  assert.equal((await call({ command: 'ls', timeout: 5_000 })).timeout, 5_000);
  assert.equal((await call({ command: 'npm test' })).timeout, 15_000);
  assert.equal((await call(long)).timeout, 15_000);
  assert.deepEqual(JSON.parse(await readFile(captured, 'utf8')).tool_input, long, 'the guard judges what the model asked for');
  const text = (result) => result.content.map((part) => part.text);
  const ended = { tool: 'shell', sessionID: 'ses_own', id: 'call_cap', status: 'completed', result: { output: { exitCode: 0 }, content: [{ type: 'text', text: 'ok' }] } };
  hooks['execute.after'](ended);
  assert.deepEqual(text(ended.result), ['ok', 'Warning only, the call proceeds: long call [H-49]\n\noverride noted']);
  assert.deepEqual(ended.result.output, { exitCode: 0 });
  const next = { ...ended, result: { content: [{ type: 'text', text: 'ok' }] } };
  hooks['execute.after'](next);
  assert.deepEqual(text(next.result), ['ok'], 'a warning is given once');
});
