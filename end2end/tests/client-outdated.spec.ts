// #2333: a tab running another WASM build is stopped at the server-function
// boundary. The author keeps their unsaved text and reloads by choice
// (docs/adr/drafts/stale-web-client-build-handshake.md).
import type { Route } from "@playwright/test";
import { test, expect } from "./fixtures";
import { click, waitForMount } from "./helpers";
import { allowSecondBoot } from "./bootBudget";
import { createPostViaApi } from "./posts";
import { SEL } from "./selectors";

const BANNER = '[data-test="client-outdated"]';

test("an outdated tab keeps unsaved editor text and reloads into the current build", async ({
  page,
  registeredPage,
}) => {
  const { post_id } = await createPostViaApi(page, {
    body: "Stored body",
    publish: false,
  });
  await registeredPage(`/posts/${post_id}/edit`);
  await expect(page.locator(SEL.postBody)).toHaveValue(/Stored body/);

  // Stand in for a tab booted before a deploy: every server-function call names
  // a build this server does not serve.
  const staleBuild = (route: Route) =>
    route.continue({
      headers: {
        ...route.request().headers(),
        "x-jaunder-build": "/assets/csr_bg-stale.wasm",
      },
    });
  await page.route("**/api/**", staleBuild);

  const unsaved = "Unsaved edit the author must not lose";
  await page.fill(SEL.postBody, unsaved);
  const rejected = page.waitForResponse((response) =>
    response.url().includes("/api/posts/update"),
  );
  await click(page, SEL.publishButton("false"));
  expect((await rejected).status()).toBe(412);

  await expect(page.locator(BANNER)).toBeVisible();
  await expect(page.locator(BANNER)).toContainText("Jaunder was updated");
  await expect(page.locator(SEL.postBody)).toHaveValue(unsaved);

  // The reloaded document boots the build this server serves.
  await page.unroute("**/api/**", staleBuild);
  allowSecondBoot(
    page,
    "the outdated-build banner's Reload is the one in-app document load, and the reloaded tab must boot the served build",
  );
  // The old document is already mounted, so wait for the new one to load first.
  const reloaded = page.waitForEvent("domcontentloaded");
  await page.locator(BANNER).getByRole("button", { name: "Reload" }).click();
  await reloaded;
  await waitForMount(page);

  // Loading the editor is itself a server-function call; the rejected save
  // never applied.
  await expect(page.locator(SEL.postBody)).toHaveValue(/Stored body/);
  await expect(page.locator(BANNER)).toHaveCount(0);
});
