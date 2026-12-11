import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ComposeImageBuilder } from './compose-image-builder.mjs';

const success = { code: 0, signal: null, tail: '' };
const failure = (diagnostic, command = diagnostic.startsWith('npm') ? 'npm ci' : 'apt-get update') => ({
  code: 1, signal: null,
  tail: `${diagnostic}\nfailed to solve: process "/bin/sh -c ${command}" did not complete successfully: exit code: 1`,
});

class BuildFixture {
  calls = [];
  delays = [];
  messages = [];
  constructor(results) {
    this.builder = new ComposeImageBuilder({
      run: async (args) => { this.calls.push(args); return results.shift(); },
      sleep: async (delay) => { this.delays.push(delay); },
      report: (message) => { this.messages.push(message); },
    });
  }
}

for (const diagnostic of [
  'npm error code ETIMEDOUT', 'npm ERR! code ECONNRESET', 'npm error code EAI_AGAIN',
  'E: Failed to fetch http://archive.ubuntu.com/noble/Packages.gz File has unexpected size (42 != 43). Mirror sync in progress?',
  'E: Failed to fetch http://security.ubuntu.com/package.deb 404  Not Found',
  'E: Failed to fetch http://archive.ubuntu.com/Packages Hash Sum mismatch',
]) {
  test(`retries download failure: ${diagnostic}`, async () => {
    const fixture = new BuildFixture([failure(diagnostic), success]);
    assert.equal(await fixture.builder.build(['build', 'gateway']), success);
    assert.deepEqual(fixture.delays, [5000]);
    assert.deepEqual(fixture.calls, [['compose', 'build', 'gateway'], ['compose', 'build', 'gateway']]);
  });
}

test('caps retries at three total attempts with bounded backoff', async () => {
  const failed = failure('npm error code ETIMEDOUT');
  const fixture = new BuildFixture([failed, failed, failed]);
  assert.equal(await fixture.builder.build(['build', 'web']), failed);
  assert.equal(fixture.calls.length, 3);
  assert.deepEqual(fixture.delays, [5000, 15000]);
});

for (const diagnostic of ['cargo compile failed', 'npm error code E401', 'npm error code ERESOLVE',
  'gateway readiness timed out', 'test ETIMEDOUT', 'permission denied', '']) {
  test(`does not retry unknown or product failure: ${diagnostic}`, async () => {
    const failed = failure(diagnostic);
    const fixture = new BuildFixture([failed]);
    assert.equal(await fixture.builder.build(['build', 'gateway']), failed);
    assert.equal(fixture.calls.length, 1);
    assert.deepEqual(fixture.delays, []);
  });
}

test('does not retry termination, even with a download diagnostic', async () => {
  const terminated = { ...failure('npm error code ETIMEDOUT'), signal: 'SIGTERM' };
  const fixture = new BuildFixture([terminated]);
  assert.equal(await fixture.builder.build(['build', 'web']), terminated);
  assert.deepEqual(fixture.delays, []);
});

test('does not start a build after cancellation', async () => {
  const fixture = new BuildFixture([]);
  await assert.rejects(fixture.builder.build(['build', 'web'], AbortSignal.abort()));
  assert.deepEqual(fixture.calls, []);
});

for (const command of ['cargo build', 'npm run build', 'npm ci && npm run build']) {
  test(`does not retry a later failed compile step: ${command}`, async () => {
    const failed = failure('npm error code ETIMEDOUT', command);
    const fixture = new BuildFixture([failed]);
    assert.equal(await fixture.builder.build(['build', 'web']), failed);
    assert.deepEqual(fixture.delays, []);
  });
}

test('requires a terminal BuildKit failure, not just a log signature', async () => {
  const failed = { code: 1, signal: null, tail: 'npm error code ETIMEDOUT' };
  const fixture = new BuildFixture([failed]);
  assert.equal(await fixture.builder.build(['build', 'web']), failed);
  assert.deepEqual(fixture.delays, []);
});
