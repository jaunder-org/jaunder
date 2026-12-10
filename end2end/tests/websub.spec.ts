import { test, expect } from "./fixtures";
import {
  click,
  goto,
  signInAs,
  signInAsNewUser,
  waitForSelector,
} from "./helpers";
import { openAreaDestination } from "./settings-areas";
import { redriveDeadLettersViaCli, seedDeadLettersViaTool } from "./seed";
import { findPingWave, type CapturedPing } from "./websub";

function capturedPingLine(feedUrl: string, sentAt: string): string {
  const ping: CapturedPing = {
    hub_url: "https://hub.example.test/",
    feed_url: feedUrl,
    sent_at: sentAt,
  };
  return JSON.stringify(ping);
}

const RSS_URL = "http://localhost:3000/~alice/feed.rss";
const ATOM_URL = "http://localhost:3000/~alice/feed.atom";
const SITE_URL = "http://localhost:3000/feed.rss";

test("records before the cursor cannot satisfy a ping wave", async () => {
  const lines = [
    capturedPingLine(RSS_URL, "before-rss"),
    capturedPingLine(ATOM_URL, "before-atom"),
    capturedPingLine(SITE_URL, "after-site"),
  ];

  expect(findPingWave(lines, 2, [RSS_URL, ATOM_URL])).toBeUndefined();
});

test("an unrelated Site Syndication Feed ping cannot complete a wave", async () => {
  const lines = [
    capturedPingLine(RSS_URL, "rss"),
    capturedPingLine(SITE_URL, "site"),
  ];

  expect(findPingWave(lines, 0, [RSS_URL, ATOM_URL])).toBeUndefined();
});

test("a missing expected URL leaves the wave incomplete", async () => {
  const lines = [capturedPingLine(RSS_URL, "rss")];

  expect(findPingWave(lines, 0, [RSS_URL, ATOM_URL])).toBeUndefined();
});

test("duplicate requested URLs collapse to one result", async () => {
  const lines = [capturedPingLine(RSS_URL, "rss")];

  const wave = findPingWave(lines, 0, [RSS_URL, RSS_URL]);
  expect(wave?.map((ping) => ping.feed_url)).toEqual([RSS_URL]);
});

test("duplicate captured URLs preserve the first matching record", async () => {
  const lines = [
    capturedPingLine(RSS_URL, "first"),
    capturedPingLine(RSS_URL, "second"),
  ];

  const wave = findPingWave(lines, 0, [RSS_URL]);
  expect(wave?.map((ping) => ping.sent_at)).toEqual(["first"]);
});

test("a complete wave follows deduplicated request order", async () => {
  const lines = [
    capturedPingLine(RSS_URL, "rss"),
    capturedPingLine(ATOM_URL, "atom"),
  ];

  const wave = findPingWave(lines, 0, [ATOM_URL, RSS_URL, ATOM_URL]);
  expect(wave?.map((ping) => ping.feed_url)).toEqual([ATOM_URL, RSS_URL]);
});

test("operator understands, pages, redrives, and rejects stale WebSub work", async ({
  page,
}) => {
  await signInAs(page, "testoperator");
  await goto(page, "/admin/websub");

  const deadLetters = page.locator('[data-test="websub-dead-letters"]');
  const redrive = '[data-test="websub-redrive"]';

  await expect(
    page.locator('[data-test="websub-recovery-guidance"]'),
  ).toContainText(
    "automatic processing stopped after retries were exhausted or publication encountered a terminal, non-retryable failure",
  );
  await expect(
    page.locator('[data-test="websub-recovery-guidance"]'),
  ).toContainText("retained for seven days");
  await expect(deadLetters.locator(".j-sub")).toContainText(
    "could not rebuild its cached public Syndication Feed representation",
  );
  await expect(deadLetters.locator(".j-sub")).toContainText(
    "correct storage, site identity, or configuration problems",
  );
  await expect(deadLetters.locator(".j-sub")).toContainText(
    "could not send a WebSub Publish Ping after regeneration",
  );
  await expect(deadLetters.locator(".j-sub")).toContainText(
    "correct the WebSub Hub, network, HTTP, or redirect problem",
  );

  // Oldest first: the regenerations are older than the publication, and the
  // two oldest regenerations fall on the second page of fifty.
  const regenerationIds = await seedDeadLettersViaTool("regeneration", 51);
  const publicationIds = await seedDeadLettersViaTool("publication", 1);
  // Leave through the Settings page and return, remounting the WebSub page so
  // it re-reads the seeded dead letters.
  await openAreaDestination(page, "/settings", {
    url: "/admin/websub",
    ready: '[data-test="websub-dead-letters"] tbody tr',
  });

  await expect(deadLetters.locator("tbody tr")).toHaveCount(50);
  await expect(
    deadLetters.getByRole("columnheader", { name: "Select" }),
  ).toBeVisible();
  await expect(deadLetters).toContainText(
    "Address the reported cause, then select rows to redrive.",
  );
  await expect(deadLetters).toContainText(
    "If any selected row is stale or no longer dead-lettered, none are redriven.",
  );
  const publicationRow = deadLetters.locator("tbody tr").filter({
    has: page.getByLabel(`Select job ${publicationIds[0]}`, { exact: true }),
  });
  await expect(publicationRow).toContainText("feed.publish");
  await expect(publicationRow).toContainText("/~websub-fixture-0/feed.rss");

  // The second-oldest regeneration, whose feed is not the publication's: a
  // regenerated feed may enqueue its own publication, which would make the
  // stale publication below newer work rather than a redriven dead letter.
  await click(page, '[data-test="websub-next-page"]');
  const redriveRow = deadLetters.locator("tbody tr").filter({
    has: page.getByLabel(`Select job ${regenerationIds[1]}`, { exact: true }),
  });
  await expect(redriveRow).toBeVisible();
  await expect(redriveRow).toContainText("feed.regenerate");
  await expect(redriveRow).toContainText("/~websub-fixture-1/feed.rss");
  await redriveRow.locator('input[type="checkbox"]').check();
  await click(page, redrive);
  await expect(deadLetters.locator("p.success")).toContainText(
    "Selected dead-letter jobs queued for redrive.",
  );
  await expect(deadLetters.locator("tbody tr")).toHaveCount(50);
  await expect(deadLetters.locator(redrive)).toBeDisabled();

  const staleRow = deadLetters.locator("tbody tr").filter({
    has: page.getByLabel(`Select job ${publicationIds[0]}`, { exact: true }),
  });
  await staleRow.locator('input[type="checkbox"]').check();
  await expect(deadLetters.locator(redrive)).toBeEnabled();
  await redriveDeadLettersViaCli([String(publicationIds[0])]);
  await click(page, redrive);
  await expect(deadLetters.locator("p.error")).toContainText(
    "one or more jobs are absent, expired, not dead-lettered, or have newer work under the same key",
  );
});

test("operator persists the configured WebSub hub", async ({ page }) => {
  await signInAs(page, "testoperator");
  await goto(page, "/admin/websub");

  const hub = page.locator('input[name="hub_url"]');
  await waitForSelector(page, 'input[name="hub_url"]');
  await hub.fill("https://hub.operator.example/");
  await click(page, 'button:has-text("Save WebSub Hub")');
  await expect(page.locator("p.success")).toContainText("WebSub hub saved.");
  await expect(hub).toHaveValue("https://hub.operator.example/");
});

test("nonoperators cannot inspect the WebSub recovery surface", async ({
  page,
}) => {
  await signInAsNewUser(page);
  await goto(page, "/admin/websub");

  await expect(page.locator("p.error").first()).toBeVisible();
  await expect(page.locator("table.j-table")).toHaveCount(0);
});
