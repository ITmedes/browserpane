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
    // Match package-manager diagnostics, not generic timeouts or failed tests.
    return /npm (?:ERR!|error) code (?:ETIMEDOUT|ECONNRESET|EAI_AGAIN)\b/.test(tail)
      || /(?:E: )?Failed to fetch [^\n]+(?:File has unexpected size|Hash Sum mismatch|404\s+Not Found|Connection timed out|Temporary failure resolving)/i.test(tail);
  }
}
