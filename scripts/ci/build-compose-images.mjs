#!/usr/bin/env node
import { spawn } from 'node:child_process';
import { setTimeout } from 'node:timers/promises';
import { ComposeImageBuilder } from './compose-image-builder.mjs';

class ComposeBuildCommand {
  static arguments(values) {
    const options = [];
    const services = [];
    const buildOptions = [];
    for (let index = 0; index < values.length; index += 1) {
      const value = values[index];
      if (value === '--with-dependencies') {
        buildOptions.push(value);
      } else if (value === '--file' || value === '--profile') {
        const argument = values[++index];
        if (!argument || argument.startsWith('-')) throw new Error(`${value} requires a value`);
        options.push(value, argument);
      } else if (/^[a-zA-Z0-9][a-zA-Z0-9_-]*$/.test(value)) {
        services.push(value);
      } else {
        throw new Error(`Unsupported build argument: ${value}`);
      }
    }
    if (!services.length) throw new Error('Specify at least one Compose service to build');
    return [...options, 'build', ...buildOptions, ...services];
  }

  static run(args, signal) {
    return new Promise((resolve, reject) => {
      const child = spawn('docker', args, { stdio: ['ignore', 'pipe', 'pipe'], signal });
      let tail = Buffer.alloc(0);
      const collect = (chunk) => {
        tail = Buffer.concat([tail, chunk]).subarray(-16384);
      };
      child.stdout.on('data', collect).pipe(process.stdout, { end: false });
      child.stderr.on('data', collect).pipe(process.stderr, { end: false });
      child.once('error', reject);
      child.once('close', (code, childSignal) => resolve({ code, signal: childSignal, tail: tail.toString() }));
    });
  }

  static async main() {
    const args = this.arguments(process.argv.slice(2));
    const controller = new AbortController();
    const interrupt = () => controller.abort();
    process.once('SIGINT', interrupt);
    process.once('SIGTERM', interrupt);
    try {
      const builder = new ComposeImageBuilder({
        run: this.run,
        sleep: (delay, signal) => setTimeout(delay, undefined, { signal }),
        report: (message) => process.stderr.write(`${message}\n`),
      });
      const result = await builder.build(args, controller.signal);
      process.exitCode = result.code ?? 1;
    } finally {
      process.removeListener('SIGINT', interrupt);
      process.removeListener('SIGTERM', interrupt);
    }
  }
}

ComposeBuildCommand.main().catch((error) => {
  console.error(error instanceof Error ? error.message : 'Compose image build failed');
  process.exitCode = 1;
});
