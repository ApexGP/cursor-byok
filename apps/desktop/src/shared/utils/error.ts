export function isAbortError(cause: unknown): boolean {
  return typeof cause === "object"
    && cause !== null
    && "name" in cause
    && cause.name === "AbortError";
}

export function errorMessage(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}
