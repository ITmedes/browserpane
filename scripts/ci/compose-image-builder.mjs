/** Retry downloads during image construction, never application/runtime stages. */
export class ComposeImageBuilder {
  #run;
  #sleep;
  #report;

  constructor({ run, sleep, report }) {
    this.#run = run;
    this.#sleep = sleep;
    this.#report = report;
  }

  async build(args, signal) {
    const delays = [5000, 15000];
    for (let attempt = 0; ; attempt += 1) {
      signal?.throwIfAborted();
      const result = await this.#run(['compose', ...args], signal);
      if (result.code === 0 || result.signal || signal?.aborted
          || attempt === delays.length || !this.#isTransientDownload(result.tail)) return result;
      this.#report(`Transient image download failure; retry ${attempt + 1}/${delays.length} in ${delays[attempt]} ms.`);
      await this.#sleep(delays[attempt], signal);
    }
  }

  #isTransientDownload(tail) {
    // Require BuildKit's terminal failed step as well as a download diagnostic.
    // An earlier download warning must not turn a later compile error into a retry.
    const terminal = [...tail.matchAll(/failed to solve: process "([^"\n]+)" did not complete successfully: exit code: \d+/g)].at(-1);
    if (!terminal) return false;
    const command = terminal[1];
    const npmDownload = /\bnpm ci\b/.test(command) && !/\bnpm run\b/.test(command)
      && /npm (?:ERR!|error) code (?:ETIMEDOUT|ECONNRESET|EAI_AGAIN)\b/.test(tail);
    const aptDownload = /\bapt-get (?:update|install)\b/.test(command)
      && /(?:E: )?Failed to fetch [^\n]+(?:File has unexpected size|Hash Sum mismatch|404\s+Not Found|Connection timed out|Temporary failure resolving)/i.test(tail);
    return npmDownload || aptDownload;
  }
}
