export type AdminRequest = {
  readonly context: string;
  readonly kind: 'refresh' | 'mutation';
};

/** Owns response ordering; background reads must never supersede a mutation. */
export class AdminRequestCoordinator {
  private context = '';
  private current: AdminRequest | undefined;

  public setContext(context: string): void {
    if (context === this.context) return;
    this.context = context;
    this.invalidate();
  }

  public begin(context: string, kind: AdminRequest['kind']): AdminRequest | undefined {
    this.setContext(context);
    if (this.current?.kind === 'mutation') return undefined;
    const request = { context, kind };
    this.current = request;
    return request;
  }

  public isCurrent(request: AdminRequest, context: string): boolean {
    return this.current === request && request.context === context;
  }

  public finish(request: AdminRequest): void {
    if (this.current === request) this.invalidate();
  }

  public invalidate(): void {
    this.current = undefined;
  }
}
