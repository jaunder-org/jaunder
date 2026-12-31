import { execFileSync } from "node:child_process";
import {
  closeSync,
  existsSync,
  fstatSync,
  openSync,
  readSync,
  statSync,
} from "node:fs";

/**
 * Resolve a capture-file absolute path by asking the `test-support` binary, so the
 * capture layout lives only in the Rust `host` crate and is never restated in
 * TypeScript. Mirrors `seed.ts`'s `seedPostsViaTool` — `test-support` is on PATH and
 * inherits `JAUNDER_CAPTURE_DIR` (this worker's server instance's capture directory,
 * #2076) in both host and VM runs. Exits non-zero (throwing here) if
 * `JAUNDER_CAPTURE_DIR` is unset, so a misconfigured run fails loudly.
 */
export function capturePathViaTool(
  stream: "mail" | "websub" | "diag" | "otel" | "otel-logs",
): string {
  return execFileSync("test-support", ["capture-path", stream], {
    stdio: "pipe",
    env: process.env,
  })
    .toString()
    .trim();
}

/**
 * How much of the capture file at `path` is written now, so that a test can
 * later read only what came after it: a shard's capture holds every earlier
 * test's output, and reading all of it on each poll grows with the shard.
 */
export function captureOffset(path: string): number {
  return existsSync(path) ? statSync(path).size : 0;
}

/**
 * Every non-empty line of the capture file at `path` from byte `from` on; none
 * if it is absent. A line cut by `from` comes back partial, so a caller that
 * parses lines must skip one it cannot read.
 */
export function captureLines(path: string, from = 0): string[] {
  if (!existsSync(path)) return [];
  const file = openSync(path, "r");
  try {
    const length = fstatSync(file).size - from;
    if (length <= 0) return [];
    const bytes = Buffer.alloc(length);
    const read = readSync(file, bytes, 0, length, from);
    return bytes
      .subarray(0, read)
      .toString("utf8")
      .split("\n")
      .filter((line) => line.length > 0);
  } finally {
    closeSync(file);
  }
}
