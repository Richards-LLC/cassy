#!/usr/bin/env node
// Run the shipped plugin in the installed OpenCode against a scripted model:
// #3058's three-minute job and "status?", shortened to a 20-second job.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

const installed = spawnSync('opencode', ['--version'], { encoding: 'utf8' }).stdout?.trim() ?? '';
const plugin = join(dirname(fileURLToPath(import.meta.url)), '../crates/cas-mux/src/opencode_plugin');
const WARNING = 'Warning only, the call proceeds: long foreground call [H-49]';
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

test('a supervisor answers "status?" while its job runs on, and is told when it ends', { skip: !/\bv?2\.\d/.test(installed) && 'needs OpenCode 2.x', timeout: 120_000 }, async (t) => {
  const root = mkdtempSync(join(tmpdir(), 'cas-opencode-reachable-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  for (const folder of ['home', 'work', 'bin', '.cas/opencode/sessions']) mkdirSync(join(root, folder), { recursive: true });
  const finished = join(root, 'finished');
  writeFileSync(join(root, 'work/suite.sh'), `#!/bin/sh\necho 'running 42 tests'\nsleep 20\ntouch ${finished}\necho '41 passed, 1 failed'\nexit 1\n`);
  // Cassy's guard, warning as H-49 does for a 600-second foreground wait.
  writeFileSync(join(root, 'bin/cas'), `#!/bin/sh\ncat > /dev/null\necho '${JSON.stringify({ hookSpecificOutput: { additionalContext: WARNING } })}'\n`);
  for (const script of ['work/suite.sh', 'bin/cas']) chmodSync(join(root, script), 0o755);

  // The model asks for the job once, in the foreground, and answers everything after it in one line.
  const requests = [];
  const model = http.createServer((request, response) => {
    if (request.method === 'GET') return response.end(JSON.stringify({ object: 'list', data: [{ id: 'mock', object: 'model' }] }));
    let body = '';
    request.on('data', (chunk) => { body += chunk; });
    request.on('end', () => {
      const { messages, tools } = JSON.parse(body);
      const asked = messages.some((message) => message.tool_calls);
      if (tools?.length) requests.push({ at: Date.now(), messages, finished: existsSync(finished) });
      const delta = !tools?.length || asked
        ? { role: 'assistant', content: tools?.length ? 'The suite is still running.' : 'Suite run' }
        : { role: 'assistant', tool_calls: [{ index: 0, id: 'call_suite', type: 'function', function: { name: 'shell', arguments: JSON.stringify({ command: './suite.sh', timeout: 600_000 }) } }] };
      const chunk = { id: 'c', object: 'chat.completion.chunk', created: 1, model: 'mock' };
      response.writeHead(200, { 'Content-Type': 'text/event-stream', Connection: 'close' });
      response.write(`data: ${JSON.stringify({ ...chunk, choices: [{ index: 0, delta, finish_reason: null }] })}\n\n`);
      response.write(`data: ${JSON.stringify({ ...chunk, choices: [{ index: 0, delta: {}, finish_reason: delta.content ? 'stop' : 'tool_calls' }], usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 } })}\n\n`);
      response.end('data: [DONE]\n\n');
    });
  });
  await new Promise((resolve) => model.listen(0, '127.0.0.1', resolve));
  t.after(() => model.close());

  const config = {
    default_agent: 'cassy-supervisor', permissions: [{ action: '*', resource: '*', effect: 'allow' }],
    agent: { 'cassy-supervisor': { mode: 'primary', prompt: 'Test supervisor.', model: 'local/mock', permission: { bash: 'allow' } }, title: { model: 'local/mock' } },
    // What `PtyConfig::opencode` adds for a supervisor on a local server.
    compaction: { background: false },
    policies: [{ action: 'provider.use', resource: '*', effect: 'deny' }, { action: 'provider.use', resource: 'local', effect: 'allow' }],
    providers: { local: { package: '@opencode/ai/providers/openai-compatible', settings: { baseURL: `http://127.0.0.1:${model.address().port}/v1`, apiKey: 'none' },
      models: { mock: { capabilities: { tools: true, input: ['text'], output: ['text'] }, limit: { context: 131072, output: 16384 } } } } },
    plugins: [plugin],
  };
  const home = Object.fromEntries(['XDG_CONFIG_HOME', 'XDG_DATA_HOME', 'XDG_STATE_HOME', 'XDG_CACHE_HOME'].map((name) => [name, join(root, 'home', name)]));
  const env = {
    ...home, PATH: `${join(root, 'bin')}:${process.env.PATH}`, HOME: join(root, 'home'), PWD: join(root, 'work'), OPENCODE_PASSWORD: 'test', OPENCODE_DB: join(root, 'opencode.db'),
    OPENCODE_DISABLE_FREE_MODELS: '1', OPENCODE_DISABLE_AUTOUPDATE: '1', OPENCODE_DISABLE_MODELS_FETCH: '1', OPENCODE_CONFIG_CONTENT: JSON.stringify(config),
    // Nothing here may reach a hosted service.
    HTTPS_PROXY: 'http://127.0.0.1:1', HTTP_PROXY: 'http://127.0.0.1:1', NO_PROXY: 'localhost,127.0.0.1',
    CAS_SESSION_ID: 'opencode-test', CAS_OPENCODE_SESSION_ID: 'ses_launch', CAS_OPENCODE_TRANSPORT: 'acp', CAS_AGENT_ROLE: 'supervisor', CAS_ROOT: join(root, '.cas'),
  };
  const server = spawn('opencode', ['serve', '--port', '0', '--hostname', '127.0.0.1'], { cwd: join(root, 'work'), env, stdio: ['ignore', 'pipe', 'pipe'] });
  t.after(() => server.kill());
  let log = '';
  for (const stream of [server.stdout, server.stderr]) stream.on('data', (chunk) => { log += chunk; });
  let address;
  for (let waited = 0; !(address = /listening on (http:\S+)/.exec(log)?.[1]); waited += 100) {
    assert.ok(waited < 30_000 && server.exitCode === null, `OpenCode did not start: ${log}`);
    await sleep(100);
  }
  const api = async (path, body) => {
    const response = await fetch(address + path, { method: 'POST', body: JSON.stringify(body), headers: { Authorization: `Basic ${btoa('opencode:test')}`, 'Content-Type': 'application/json' } });
    assert.ok(response.ok, `${path}: ${response.status} ${log}`);
    return (await response.json()).data;
  };
  const session = (await api('/api/session', { agent: 'cassy-supervisor' })).id;
  // The pane host names the session an ACP server opened.
  writeFileSync(join(root, '.cas/opencode/sessions/opencode-test.acp-session'), session);
  const until = async (what, found) => {
    for (let waited = 0; !found(); waited += 100) {
      assert.ok(waited < 60_000, `${what} within 60 s: ${JSON.stringify(requests.map((request) => request.messages.at(-1)))} ${log}`);
      await sleep(100);
    }
    return found();
  };
  const said = (text) => (request) => request.messages.some((message) => message.role !== 'system' && JSON.stringify(message.content).includes(text));

  await api(`/api/session/${session}/prompt`, { text: 'Run ./suite.sh and tell me which tests failed.' });
  await until('the model starts the job', () => requests[0]);
  await sleep(2_000);
  const asked = Date.now();
  await api(`/api/session/${session}/prompt`, { text: 'status?', delivery: 'steer' });

  const status = await until('the model reads "status?"', () => requests.find(said('status?')));
  assert.equal(status.finished, false, 'the question is read while the job still runs');
  assert.ok(status.at - asked < 16_000, `read after ${status.at - asked} ms`);
  const result = status.messages.find((message) => message.role === 'tool').content;
  assert.match(result, /timeout of 15 seconds and was moved to the background/);
  assert.ok(result.includes(WARNING), `the guard's warning travels with the result: ${result}`);
  const report = await until('the model is told the job ended', () => requests.find(said('41 passed, 1 failed')));
  assert.ok(report.finished && existsSync(finished), 'the job ran to its end');
});
