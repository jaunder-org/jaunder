import { randomBytes } from "node:crypto";
import { captureLines, captureOffset, capturePathViaTool } from "./capture";
import { expect, test } from "./fixtures";
import { requestPasswordReset } from "./helpers";
import { pollUntil } from "./polling";
import { seedExpiredInvitationMailViaTool } from "./seed";

// The Collector keeps the job events' fields for the runner and the
// reset-request handler alone, and only in logs. Every other `jaunder::` log
// producer keeps only its location. The runner emits outside any span, so its
// events never become span events.
const RUNNER = "jaunder::job_queue::runner";
const RESET_REQUEST = "jaunder::job_queue::mail::reset_request";
const LOCATION = [
  "log.target",
  "log.file",
  "log.line",
  "log.module_path",
  "db.system",
];
// The fields the Collector admits for the two job producers alone.
const ADMITTED = [
  "kind",
  "attempt",
  "attempts",
  "outcome",
  "failure",
  "diagnostic",
  "payload",
  "committed",
  "identifier",
  "reason",
];
type OtlpValue = {
  stringValue?: string;
  intValue?: string;
  boolValue?: boolean;
};

type OtlpAttribute = { key: string; value: OtlpValue };

type LogRecord = {
  producer: string;
  message: string | undefined;
  attributes: Map<string, OtlpValue>;
};

type OtlpLogExport = {
  resourceLogs: Array<{
    scopeLogs: Array<{
      scope?: { name?: string };
      logRecords: Array<{
        body?: OtlpValue;
        eventName?: string;
        attributes?: OtlpAttribute[];
      }>;
    }>;
  }>;
};

function attributeMap(attributes: OtlpAttribute[] | undefined) {
  return new Map(
    (attributes ?? []).map((attribute) => [attribute.key, attribute.value]),
  );
}

function logRecords(path: string, from: number): LogRecord[] {
  return captureLines(path, from).flatMap((line) => {
    let exported: OtlpLogExport;
    try {
      exported = JSON.parse(line) as OtlpLogExport;
    } catch {
      // The Collector may be appending its final JSON line while we poll, and
      // a line cut by `from` was written before the test began.
      return [];
    }
    return exported.resourceLogs.flatMap((resource) =>
      resource.scopeLogs.flatMap((scope) =>
        scope.logRecords.map((record) => {
          const attributes = attributeMap(record.attributes);
          // Facade records name their producer in `log.target`, as the
          // Collector's own producer rule does.
          const producer =
            scope.scope?.name === "log"
              ? (attributes.get("log.target")?.stringValue ?? "log")
              : (scope.scope?.name ?? "");
          return {
            producer,
            message: record.body?.stringValue ?? record.eventName,
            attributes,
          };
        }),
      ),
    );
  });
}

function isOtherJaunder(record: LogRecord): boolean {
  return (
    record.producer.startsWith("jaunder::") &&
    record.producer !== RUNNER &&
    record.producer !== RESET_REQUEST
  );
}

function text(record: LogRecord, key: string): string | undefined {
  return record.attributes.get(key)?.stringValue;
}

/** Where each capture ends now, so a test reads only what it caused. */
function captureMarks() {
  const mark = (stream: "otel-logs" | "otel" | "diag") => {
    const path = capturePathViaTool(stream);
    return { stream, path, from: captureOffset(path) };
  };
  return [mark("otel-logs"), mark("otel"), mark("diag")] as const;
}

/** Polls the log records written from byte `from` of the log capture. */
function pollLogs<T>(
  name: string,
  describe: string,
  from: number,
  probe: (records: LogRecord[]) => T | undefined,
): Promise<T> {
  const path = capturePathViaTool("otel-logs");
  return pollUntil(name, () => probe(logRecords(path, from)), {
    intervalMs: 100,
    timeoutMs: 15_000,
    describe,
  });
}

function unique(): string {
  return randomBytes(6).toString("hex");
}

test("an unmatched reset request reaches the logs with who was asked for", async ({
  page,
}) => {
  const marks = captureMarks();
  const [logs] = marks;
  const identifier = `unmatched_${unique()}`;
  await requestPasswordReset(page, identifier);
  await expect(page.locator("p")).toContainText("a reset link will be sent");

  const unmatched = await pollLogs(
    "wait.reset_request_unmatched_log",
    "the unmatched reset request's log record",
    logs.from,
    (records) =>
      records.find(
        (record) =>
          record.producer === RESET_REQUEST &&
          record.message === "password_reset.request.unmatched" &&
          text(record, "identifier") === identifier,
      ),
  );
  expect(text(unmatched, "reason")).toBe("no_account");

  const ended = await pollLogs(
    "wait.reset_request_attempt_log",
    "a reset request's job.attempt.ended record",
    logs.from,
    (records) =>
      records.find(
        (record) =>
          record.producer === RUNNER &&
          record.message === "job.attempt.ended" &&
          text(record, "kind") === "mail.password_reset_request",
      ),
  );
  expect(text(ended, "outcome")).toBe("completed");
});

test("a dead invitation mail is logged in full, without its code", async () => {
  const marks = captureMarks();
  const [logs] = marks;
  const recipient = `expired-${unique()}@example.com`;
  const code = await seedExpiredInvitationMailViaTool(recipient);

  const dead = await pollLogs(
    "wait.job_dead_log",
    "the dead invitation mail's job.dead record",
    logs.from,
    (records) =>
      records.find(
        (record) =>
          record.producer === RUNNER &&
          record.message === "job.dead" &&
          text(record, "payload")?.includes(recipient) === true,
      ),
  );
  expect(text(dead, "kind")).toBe("mail.invitation");
  expect(dead.attributes.get("attempts")?.intValue).toBe("1");
  expect(text(dead, "failure")).toBe("expired");
  expect(text(dead, "diagnostic")).toContain("550 no such mailbox");
  expect(dead.attributes.get("committed")?.boolValue).toBe(true);
  // The code was minted by this test, so only what it caused can carry it.
  for (const { stream, path, from } of marks) {
    expect(
      captureLines(path, from).join("\n"),
      `${stream} carries the Invitation code`,
    ).not.toContain(code);
  }
});

test("other producers keep only their location and none of the job fields", async () => {
  // The server logs from other `jaunder::` targets as it starts.
  const records = await pollLogs(
    "wait.other_jaunder_logs",
    "a log record from another jaunder producer",
    // The startup records are what it checks, so it reads the whole capture.
    0,
    (records) => (records.some(isOtherJaunder) ? records : undefined),
  );
  // One assertion per rule over every record: an assertion per record would
  // put a report step per record of the whole shard's capture.
  const offending = (
    candidates: LogRecord[],
    flagged: (key: string) => boolean,
  ) =>
    candidates.flatMap((record) =>
      [...record.attributes.keys()]
        .filter(flagged)
        .map((key) => `${record.producer} ${record.message ?? ""}: ${key}`),
    );
  expect(
    offending(records.filter(isOtherJaunder), (key) => !LOCATION.includes(key)),
    "other jaunder producers keep only their location",
  ).toEqual([]);
  // Whatever the producer, `host::`, `web::` and `storage::` included, only
  // the two job producers may carry the fields admitted for them.
  expect(
    offending(
      records.filter(
        (record) =>
          record.producer !== RUNNER && record.producer !== RESET_REQUEST,
      ),
      (key) => ADMITTED.includes(key),
    ),
    "only the job producers carry the job fields",
  ).toEqual([]);
});
