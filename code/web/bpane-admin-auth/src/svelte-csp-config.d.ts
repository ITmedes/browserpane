/** Shared static CSP policy consumed by the two SvelteKit configurations. */
export const adminCsp: {
  readonly mode: 'hash';
  readonly directives: Record<string, string[]>;
};
