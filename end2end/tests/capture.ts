import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";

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

/** Every non-empty line of the capture file at `path`; none if it is absent. */
export function captureLines(path: string): string[] {
  if (!existsSync(path)) return [];
  return readFileSync(path, "utf8")
    .split("\n")
    .filter((line) => line.length > 0);
}
