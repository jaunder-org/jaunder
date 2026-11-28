import { test, expect } from "./fixtures";
import { expectAccessible } from "./accessibility";
import { BASE_URL, goto, signInAsNewUser, stallServerFn } from "./helpers";
import { navigateInApp } from "./navigate";
import { createPostViaApi } from "./posts";
import { seedPostsViaTool } from "./seed";

const PAGE = '[data-test="manage-posts-page"]';
const ROW = '[data-test="managed-post"]';

/** Matches the Manage Posts list load requested for one search term. */
function isListLoadFor(search: string) {
  return (request: import("@playwright/test").Request) =>
    request.url().endsWith("/api/posts/list_managed_posts") &&
    request.postDataJSON()?.search === search;
}

async function expectNoHorizontalOverflow(
  page: import("@playwright/test").Page,
) {
  const sizes = await page.evaluate(() => ({
    clientWidth: document.documentElement.clientWidth,
    scrollWidth: document.documentElement.scrollWidth,
  }));
  expect(sizes.scrollWidth).toBeLessThanOrEqual(sizes.clientWidth);
}

test("Manage Posts selects across pages and applies atomic bulk operations", async ({
  page,
}) => {
  const username = await signInAsNewUser(page);
  await seedPostsViaTool(username, 52, "Managed Post", { published: false });

  await goto(page, "/posts/manage");
  await expect(page.locator(PAGE)).toBeVisible();
  await expect(page.locator(ROW)).toHaveCount(50);
  await expect(
    page.getByRole("link", { name: "Manage Posts" }),
  ).toHaveAttribute("href", "/posts/manage");
  const search = page.getByLabel("Search title or slug");
  await search.fill("  MANAGED  ");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await expect(page.locator(ROW)).toHaveCount(50);
  await search.fill("does-not-exist");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await expect(page.locator(ROW)).toHaveCount(0);
  await search.fill("");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await expect(page.locator(ROW)).toHaveCount(50);

  await page.locator(ROW).first().getByRole("checkbox").check();
  await expect(page.getByText("1 selected", { exact: true })).toBeVisible();
  const firstPagePost = await page
    .locator(ROW)
    .first()
    .getAttribute("data-post-id");
  await page.getByRole("button", { name: "Next page" }).click();
  await expect
    .poll(() => page.locator(ROW).first().getAttribute("data-post-id"))
    .not.toBe(firstPagePost);
  await expect(page.locator(ROW)).toHaveCount(2);
  await page.locator(ROW).first().getByRole("checkbox").check();
  await expect(page.getByText("2 selected", { exact: true })).toBeVisible();

  let executionRequests = 0;
  let releaseExecution = () => {};
  const executionGate = new Promise<void>((resolve) => {
    releaseExecution = resolve;
  });
  const delayedExecution = async (route: import("@playwright/test").Route) => {
    executionRequests += 1;
    await executionGate;
    await route.continue();
  };
  await page.route(
    "**/api/posts/execute_management_operation",
    delayedExecution,
  );
  await page.getByRole("button", { name: "Change audience" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("exactly 2 Posts");
  await expect(dialog).toContainText("complete Audience Selection");
  await dialog.getByRole("checkbox", { name: "Subscribers" }).check();
  const confirm = dialog.getByRole("button", { name: "Confirm" });
  await confirm.click();
  await expect.poll(() => executionRequests).toBe(1);
  await expect(page.getByRole("button", { name: "Delete" })).toBeDisabled();
  releaseExecution();
  await expect(page.getByRole("status")).toHaveText(
    "Selected 2 Posts; changed 2.",
  );
  expect(executionRequests).toBe(1);
  await page.unroute(
    "**/api/posts/execute_management_operation",
    delayedExecution,
  );
  const audienceFilter = page
    .locator(".j-manage-filters")
    .getByLabel("Audience");
  await audienceFilter.selectOption("subscribers");
  await expect(page.locator(ROW)).toHaveCount(2);
  await page.getByRole("button", { name: "Select all matching" }).click();
  await expect(page.getByText("2 selected", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Change audience" }).click();
  await dialog.getByRole("checkbox", { name: "Subscribers" }).check();
  await dialog.getByRole("button", { name: "Confirm" }).click();
  await expect(page.getByRole("status")).toHaveText(
    "Selected 2 Posts; changed 0.",
  );
  await audienceFilter.selectOption("all");
  await expect(page.locator(ROW)).toHaveCount(50);

  await page.getByRole("button", { name: "Select all matching" }).click();
  await expect(page.getByText("52 selected", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Delete" }).click();
  await expect(dialog).toContainText("exactly 52 Posts");
  const count = dialog.getByLabel("Enter 52 to confirm");
  await expect(dialog.getByRole("button", { name: "Confirm" })).toBeDisabled();
  await count.fill("52");
  await dialog.getByRole("button", { name: "Confirm" }).click();
  await expect(page.getByRole("status")).toHaveText(
    "Selected 52 Posts; changed 52.",
  );
  await expect(page.getByText("No Posts match these filters.")).toBeVisible();
  await expectNoHorizontalOverflow(page);
  await expectAccessible(page);
});

test("Manage Posts discards a superseded filter's late list results", async ({
  page,
}) => {
  const username = await signInAsNewUser(page);
  await seedPostsViaTool(username, 3, "Managed Post", { published: false });

  await goto(page, "/posts/manage");
  await expect(page.locator(ROW)).toHaveCount(3);

  const isSupersededSearch = isListLoadFor("Managed");
  const releaseHeld = await stallServerFn(
    page,
    "posts/list_managed_posts",
    isSupersededSearch,
  );

  const search = page.getByLabel("Search title or slug");
  const apply = page.getByRole("button", { name: "Apply filters" });
  const heldRequestSent = page.waitForRequest(isSupersededSearch);
  await search.fill("Managed");
  await apply.click();
  const heldRequest = await heldRequestSent;
  await search.fill("does-not-exist");
  await apply.click();
  await expect(page.getByText("No Posts match these filters.")).toBeVisible();

  const heldFinished = page.waitForEvent(
    "requestfinished",
    (request) => request === heldRequest,
  );
  releaseHeld();
  await heldFinished;

  // The superseded response reached the browser before this later round trip
  // was sent, so once the page has settled it, the stale response has been
  // processed too. A non-list request keeps the barrier from repainting rows.
  const selectAll = page.getByRole("button", { name: "Select all matching" });
  const barrier = page.waitForResponse(
    "**/api/posts/resolve_management_selection",
  );
  await selectAll.click();
  await barrier;
  await expect(selectAll).toBeEnabled();

  await expect(search).toHaveValue("does-not-exist");
  await expect(page.locator(ROW)).toHaveCount(0);
  await expect(page.getByText("No Posts match these filters.")).toBeVisible();
  await expect(page.getByText("Loading…")).toHaveCount(0);
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("Manage Posts cannot page forward while a new filter's list loads", async ({
  page,
}) => {
  const username = await signInAsNewUser(page);
  await seedPostsViaTool(username, 52, "Managed Post", { published: false });

  await goto(page, "/posts/manage");
  await expect(page.locator(ROW)).toHaveCount(50);
  const nextPage = page.getByRole("button", { name: "Next page" });
  await expect(nextPage).toBeEnabled();

  // "Managed" matches all 52 Posts, so the new filter's first page also has
  // more and "Next page" stays visible throughout.
  const isNewFilter = isListLoadFor("Managed");
  const releaseHeld = await stallServerFn(
    page,
    "posts/list_managed_posts",
    isNewFilter,
  );
  const heldRequestSent = page.waitForRequest(isNewFilter);
  await page.getByLabel("Search title or slug").fill("Managed");
  await page.getByRole("button", { name: "Apply filters" }).click();
  await heldRequestSent;

  // The previous filter's page is still rendered; its cursor must not be
  // paired with the new filter.
  await expect(page.locator(ROW)).toHaveCount(50);
  await expect(nextPage).toBeDisabled();

  releaseHeld();
  await expect(page.getByText("Loading…")).toHaveCount(0);
  await expect(page.locator(ROW)).toHaveCount(50);
  await expect(nextPage).toBeEnabled();
});

test("Manage Posts keeps a stale conflict actionable and reports no success", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/app");
  const post = await createPostViaApi(page, {
    body: "# Conflict target\n\nBody",
    publish: false,
  });
  await navigateInApp(
    page,
    () => page.getByRole("link", { name: "Manage Posts" }).click(),
    { url: "/posts/manage", ready: PAGE },
  );
  const row = page.locator(`${ROW}[data-post-id="${post.post_id}"]`);
  await row.getByRole("checkbox").check();
  await page.getByRole("button", { name: "Delete" }).click();
  await expect(page.getByRole("dialog")).toContainText("exactly 1 Posts");

  const response = await page.request.post(`${BASE_URL}/api/posts/delete`, {
    form: { post_id: String(post.post_id) },
  });
  expect(response.ok(), await response.text()).toBeTruthy();
  await page
    .getByRole("dialog")
    .getByRole("button", { name: "Confirm" })
    .click();

  await expect(page.getByRole("alert")).toContainText("Selection changed");
  await expect(page.getByRole("status")).toHaveCount(0);
  await expect(page.getByRole("dialog")).toBeVisible();
});
