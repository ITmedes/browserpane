import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawnSync } from 'node:child_process';

const command = resolve(import.meta.dirname, 'build-compose-images.mjs');

for (const withDependencies of [false, true]) {
test(`CLI builds only the requested scope (dependencies: ${withDependencies}) and preserves exit status`, () => {
  const directory = mkdtempSync(join(tmpdir(), 'bpane-build-test-'));
  try {
    writeFileSync(join(directory, 'docker'), '#!/usr/bin/env node\nconsole.log(JSON.stringify(process.argv.slice(2))); process.exitCode = 7;\n', { mode: 0o755 });
    const result = spawnSync(process.execPath, [command, ...(withDependencies ? ['--with-dependencies'] : []), '--file', 'compose with spaces.yml', '--profile', 'workflow', 'workflow-worker'], {
      encoding: 'utf8', env: { ...process.env, PATH: `${directory}:${process.env.PATH}` },
    });
    assert.equal(result.status, 7, result.stderr);
    assert.deepEqual(JSON.parse(result.stdout), ['compose', '--file', 'compose with spaces.yml', '--profile', 'workflow', 'build', ...(withDependencies ? ['--with-dependencies'] : []), 'workflow-worker']);
  } finally { rmSync(directory, { recursive: true, force: true }); }
});

}

for (const args of [[], ['--file'], ['--unknown'], ['--file', '--profile'], ['gateway;echo']]) {
  test(`CLI rejects malformed build arguments ${JSON.stringify(args)}`, () => {
    const result = spawnSync(process.execPath, [command, ...args], { encoding: 'utf8' });
    assert.equal(result.status, 1);
    assert.match(result.stderr, /requires a value|Unsupported build argument|Specify at least one/);
  });
}
