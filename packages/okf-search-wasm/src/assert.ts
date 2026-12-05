/**
 * Tiger Style runtime assertion primitives for `okf-search-wasm`.
 *
 * Preconditions, postconditions, and exhaustiveness checks crash fast on programmer errors
 * rather than allowing corrupted state to propagate across the WASM boundary.
 */

/**
 * Throws an `Error` if `condition` is falsy, narrowing the TypeScript type accordingly.
 */
export function invariant(condition: unknown, message: string): asserts condition {
  if (!condition) {
    throw new Error(`okf-search-wasm invariant violated: ${message}`);
  }
}

/**
 * Compile-time and runtime exhaustiveness guard for discriminated unions.
 */
export function assertNever(value: never): never {
  throw new Error(`okf-search-wasm unexpected variant: ${String(value)}`);
}
