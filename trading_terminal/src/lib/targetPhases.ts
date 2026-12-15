// Merge the lightweight `/demo/api/target-phases` snapshot into the loaded
// target catalog. Only lifecycle metadata changes; labels, option terms and
// connection details stay on the catalog objects so the options hooks keep
// their stable structure key across phase/revision updates (#53f).

import type { DeskBackends, DeskTarget, DeskTargetPhases } from "./types";

export function mergeTargetPhases(
  current: DeskBackends | null,
  snapshot: DeskTargetPhases | null | undefined,
): DeskBackends | null {
  if (!current) return null;
  if (!snapshot || !Array.isArray(snapshot.targets)) return current;
  const updates = new Map(snapshot.targets.map((target) => [target.id, target]));
  let changed = false;
  const targets = current.targets.map((target) => {
    const update = updates.get(target.id);
    if (!update) return target;
    const phase = update.phase ?? target.phase ?? "";
    const chainRevision = update.chain_revision ?? target.chain_revision ?? 0;
    const group = update.group ?? target.group ?? "";
    if (
      phase === (target.phase ?? "") &&
      chainRevision === (target.chain_revision ?? 0) &&
      group === (target.group ?? "")
    ) {
      return target;
    }
    changed = true;
    const next: DeskTarget = {
      ...target,
      phase,
      chain_revision: chainRevision,
      group,
    };
    return next;
  });
  return changed ? { ...current, targets } : current;
}
