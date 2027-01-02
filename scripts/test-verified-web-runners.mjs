// Real zero-match and nonzero runs of both installed native runners. No browser
// is needed: the Playwright fixture exercises the test runner, not page fixtures.
import { mkdirSync, mkdtempSync, writeFileSync, readFileSync, rmSync, existsSync, symlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawnSync } from 'node:child_process';
import assert from 'node:assert/strict';

const hub = resolve(dirname(fileURLToPath(import.meta.url)), '../hub-web');
const scratch = mkdtempSync(join(hub, 'e2e/.verified-fixture-'));
const baseEnv = { ...process.env };
delete baseEnv.JOURNEY_OUTPUT;
const isolated = mkdtempSync(join(tmpdir(), 'verified-web-cwd-'));
let passed = 0;
try {
  writeFileSync(join(scratch, 'vitest.config.mjs'), `export default { test: { include: ['${scratch}/*.test.js'], environment: 'node' } };`);
  writeFileSync(join(scratch, 'playwright.config.mjs'), `export default { testDir: '${scratch}', outputDir: '${scratch}/results', testMatch: '*.spec.js' };`);
  writeFileSync(join(scratch, 'proof.test.js'), `import { test, expect } from 'vitest'; test('proof', () => expect(2+2).toBe(4));`);
  writeFileSync(join(scratch, 'proof.spec.js'), `import { test, expect } from '@playwright/test'; test('proof', () => expect(2+2).toBe(4));`);
  for (const runner of ['vitest', 'playwright']) {
    const count = join(scratch, `${runner}.count`);
    const config = join(scratch, `${runner}.config.mjs`);
    for (const zero of [true, false]) {
      writeFileSync(count, '999\n');
      const args = [join(hub, 'scripts/run-verified-tests.mjs'), runner, '--config', config];
      if (zero) args.push('no-such-test', runner === 'vitest' ? '--passWithNoTests' : '--pass-with-no-tests');
      // cas-e662 (GH #1735): Playwright runs in a cwd with no e2e/.results and no
      // JOURNEY_OUTPUT, as when a custom config puts outputDir elsewhere.
      const cwd = runner === 'playwright' ? join(isolated, String(zero)) : hub;
      if (runner === 'playwright') { mkdirSync(cwd); symlinkSync(join(hub, 'node_modules'), join(cwd, 'node_modules')); }
      const result = spawnSync(process.execPath, args, { cwd, encoding: 'utf8', env: { ...baseEnv, VERIFIED_TEST_COUNT_FILE: count } });
      process.stdout.write(result.stdout + result.stderr);
      assert.equal(result.status, zero ? 1 : 0, `${runner} ${zero ? 'zero' : 'pass'} run: ${result.error ?? ''}`);
      if (zero) {
        assert.equal(existsSync(count), false);
      } else {
        assert.equal(readFileSync(count, 'utf8'), '1\n');
        // pin: journey-bundles.py reads the default report at e2e/.results/report.json
        if (runner === 'playwright') assert.equal(JSON.parse(readFileSync(join(cwd, 'e2e/.results/report.json'), 'utf8')).stats.expected, 1);
      }
      console.log(`PASS native ${runner} ${zero ? 'zero-match refused' : 'one executed test receipted'}`);
      passed++;
    }
  }
  // A failing run: a short console with the diagnosis and evidence path, and
  // every result, passing ones included, in the JSON the consumers read.
  writeFileSync(join(scratch, 'proof.spec.js'), `import { test, expect } from '@playwright/test';
    test('quiet ' + 'pass', () => {}); // split so the code frame cannot match
    test('broken sum', async ({}, info) => { await info.attach('evidence', { body: 'kept', contentType: 'text/plain' }); expect(2+2).toBe(5); });`);
  const cwd = join(isolated, 'failing');
  mkdirSync(cwd); symlinkSync(join(hub, 'node_modules'), join(cwd, 'node_modules'));
  const count = join(scratch, 'failing.count');
  const failed = spawnSync(process.execPath, [join(hub, 'scripts/run-verified-tests.mjs'), 'playwright', '--config', join(scratch, 'playwright.config.mjs')],
    { cwd, encoding: 'utf8', env: { ...baseEnv, VERIFIED_TEST_COUNT_FILE: count } });
  const output = failed.stdout + failed.stderr;
  assert.equal(failed.status, 1, output);
  assert.equal(existsSync(count), false);
  assert.match(output, /broken sum/);
  assert.match(output, /Expected: 5/);
  assert.doesNotMatch(output, /quiet pass/);
  const report = JSON.parse(readFileSync(join(cwd, 'e2e/.results/report.json'), 'utf8'));
  assert.deepEqual([report.stats.expected, report.stats.unexpected], [1, 1]);
  const specs = report.suites.flatMap(suite => suite.specs);
  assert.deepEqual(specs.map(spec => [spec.title, spec.ok]), [['quiet pass', true], ['broken sum', false]]);
  assert.ok(specs[1].tests[0].results[0].attachments.some(attachment => attachment.name === 'evidence'));
  console.log('PASS native playwright failure is concise and fully reported');
  passed++;
} finally { rmSync(scratch, { recursive: true, force: true }); rmSync(isolated, { recursive: true, force: true }); }
console.log(`native web runner fixtures: ${passed} passed`);
