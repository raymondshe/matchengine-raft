// Single-flight coalescing for terminal read refreshes.
//
// Private-stream waves and poll timers can ask for a refresh while an earlier
// request is still in flight. Instead of launching overlapping GETs, the runner
// keeps one request active and remembers only the newest pending context; it
// starts at most one trailing request after the current one settles.

export interface SingleFlight<Context> {
  /** Runs `task` now, or queues `context` behind the active run. */
  run(context: Context): Promise<void>;
  /** Whether a request (including its trailing run) is currently active. */
  isRunning(): boolean;
}

export function createSingleFlight<Context>(
  task: (context: Context) => Promise<void>,
): SingleFlight<Context> {
  let active: Promise<void> | null = null;
  let pending: { context: Context } | null = null;

  const run = (context: Context): Promise<void> => {
    if (active) {
      pending = { context };
      return active;
    }
    const loop = async () => {
      let next: Context = context;
      let hasNext = true;
      try {
        while (hasNext) {
          await task(next);
          if (pending) {
            next = pending.context;
            pending = null;
            hasNext = true;
          } else {
            hasNext = false;
          }
        }
      } catch (error) {
        pending = null;
        throw error;
      } finally {
        active = null;
      }
    };
    active = loop();
    return active;
  };

  return { run, isRunning: () => active !== null };
}
