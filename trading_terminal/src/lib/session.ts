// Per-(target,userId) request/session guard used by the desk state loader.
// A response from an older target or user must never overwrite the current
// desk snapshot, even if it resolves after the new session started.

export function deskSessionKey(target: string, userId: number): string {
  return `${target}:${userId}`;
}

export interface SessionRequest {
  key: string;
  generation: number;
}

export class SessionRequestGate {
  private key = "";
  private generation = 0;

  begin(target: string, userId: number): SessionRequest {
    const key = deskSessionKey(target, userId);
    if (key !== this.key) {
      this.key = key;
    }
    this.generation += 1;
    return { key, generation: this.generation };
  }

  isCurrent(request: SessionRequest): boolean {
    return request.key === this.key && request.generation === this.generation;
  }

  /** The active session key after the most recent `begin`. */
  currentKey(): string {
    return this.key;
  }
}

/** Keeps a cached value only when it belongs to the active session key. */
export function sessionValue<T>(
  snapshot: { key: string; value: T } | null | undefined,
  activeKey: string,
): T | null {
  return snapshot && snapshot.key === activeKey ? snapshot.value : null;
}
