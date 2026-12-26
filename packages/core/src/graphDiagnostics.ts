export interface Diagnostic {
  severity: 'error' | 'warning';
  code?: 'no-input' | 'unreachable' | 'excluded-inbounds' | 'disjoint-path';
  message: string;
  nodeId?: string;
  fieldKey?: string;
  rowId?: string;
  controlId?: string;
  outputId?: string;
  portId?: string;
  scope?: 'defaults';
}

export function uniqueDiagnostics(issues: Diagnostic[]) {
  const seen = new Set<string>();
  return issues.filter((issue) => {
    const key = JSON.stringify([
      issue.severity,
      issue.code,
      issue.nodeId,
      issue.fieldKey,
      issue.rowId,
      issue.controlId,
      issue.outputId,
      issue.portId,
      issue.scope,
      issue.message,
    ]);
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

export function graphError(error: unknown) {
  const data = error !== null && typeof error === 'object' ? error : {};
  return {
    message: 'message' in data && typeof data.message === 'string' ? data.message : String(error),
    nodeId: 'nodeId' in data && typeof data.nodeId === 'string' ? data.nodeId : undefined,
    fieldKey: 'fieldKey' in data && typeof data.fieldKey === 'string' ? data.fieldKey : undefined,
    rowId: 'rowId' in data && typeof data.rowId === 'string' ? data.rowId : undefined,
  };
}

/** Internal relay nodes have no canvas wires. Report real problems on their owning card. */
export function compositeDiagnostics(
  {
    origins,
    references,
  }: { origins: ReadonlyMap<string, string>; references: ReadonlySet<string> },
  issues: Diagnostic[],
): Diagnostic[] {
  return issues.flatMap((issue) => {
    if (!issue.nodeId) return [issue];
    const owner = origins.get(issue.nodeId);
    if (
      issue.severity === 'warning' &&
      (issue.code === 'no-input' || issue.code === 'unreachable') &&
      (owner || references.has(issue.nodeId))
    )
      return [];
    return [owner ? { ...issue, nodeId: owner } : issue];
  });
}
