import {
  test,
  expect,
  slowBrowserFirstNavigationTimeoutMs,
  type NewTracedContext,
} from "./fixtures";
import type { Page } from "@playwright/test";
import {
  BASE_URL,
  goto,
  click,
  waitForSelector,
  signInAs,
  signInAsNewUserKnown,
  stallServerFn,
  subscribeTo,
  unsubscribeFrom,
} from "./helpers";
import { fetchFeedSnapshot } from "./feeds";
import { seedConfigViaTool } from "./seed";
import { navigateInApp } from "./navigate";
import {
  openComposerControl,
  openComposerFromSidebar,
  selectComposerAudience,
} from "./posts";
import { allowSecondBoot } from "./bootBudget";
import { SEL } from "./selectors";

// Content Visibility — Layer A end-to-end (Task 22).
//
// Drives the whole chain through the real UI: the post-editor audience picker
// (independent built-in and named-audience checkboxes), Subscribe/Unsubscribe
// on a profile, named-audience management on `/audiences`, viewer-aware read
// filtering on timelines and permalinks, and the Public-only published feed.
//
// A non-visible post resolves to the "Post not found" error page (the storage
// layer returns the same masked not-found for both private and audience-gated
// posts), so "cannot see" is asserted as `.error` "Post not found" on the
// permalink and absence of the title on the timeline.

/** Open the composer, write a titled post, pick a base audience, and publish. */
async function publishWithBaseAudience(
  page: Page,
  title: string,
  base: "public" | "subscribers" | "private",
  openInApp = false,
): Promise<string> {
  if (openInApp) {
    await openComposerFromSidebar(page);
  } else {
    await goto(page, "/posts/new");
  }
  await page.fill(SEL.postBody, `# ${title}\n\nBody for ${title}`);
  await selectComposerAudience(page, base);
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);
  await expect(page.locator(SEL.saveSummary)).toContainText("Post published.");
  const href = await page
    .locator('[data-test="permalink-link"]')
    .getAttribute("href");
  expect(href, `permalink for "${title}"`).toBeTruthy();
  return href!;
}

/** Visit a permalink and assert the post body IS rendered (viewer can see it). */
async function expectPostVisible(
  newContext: NewTracedContext,
  permalink: string,
  title: string,
  firstNavigationTimeoutMs: number,
  loginAs?: { username: string; password: string },
): Promise<void> {
  const ctx = await newContext();
  try {
    const page = await ctx.newPage();
    if (loginAs) {
      await signInAs(page, loginAs.username);
    }
    await goto(page, permalink, { timeout: firstNavigationTimeoutMs });
    await expect(page.locator("article h1")).toHaveText(title);
  } finally {
    await ctx.close();
  }
}

/** Visit a permalink and assert the viewer is denied (Post not found). */
async function expectPostHidden(
  newContext: NewTracedContext,
  permalink: string,
  title: string,
  firstNavigationTimeoutMs: number,
  loginAs?: { username: string; password: string },
): Promise<void> {
  const ctx = await newContext();
  try {
    const page = await ctx.newPage();
    if (loginAs) {
      await signInAs(page, loginAs.username);
    }
    await goto(page, permalink, { timeout: firstNavigationTimeoutMs });
    await expect(page.locator(SEL.error)).toContainText("Post not found");
    await expect(page.locator("body")).not.toContainText(title);
  } finally {
    await ctx.close();
  }
}

// ── Scenario 1: Private ──────────────────────────────────────────────────────

test("Private post: hidden from anonymous and non-subscriber, visible to author", async ({
  page,
  tracedContext,
}, testInfo) => {
  const firstNav = slowBrowserFirstNavigationTimeoutMs(testInfo, 20_000);

  const author = await signInAsNewUserKnown(page);
  const permalink = await publishWithBaseAudience(
    page,
    "Private Secret",
    "private",
  );

  // A second registered user who never subscribes.
  const otherCtx = await tracedContext();
  const otherPage = await otherCtx.newPage();
  const other = await signInAsNewUserKnown(otherPage);
  await otherCtx.close();

  // Anonymous visitor: hidden on permalink.
  await expectPostHidden(tracedContext, permalink, "Private Secret", firstNav);

  // Logged-in non-subscriber: hidden on permalink.
  await expectPostHidden(
    tracedContext,
    permalink,
    "Private Secret",
    firstNav,
    other,
  );

  // The author themselves can see it. The subject is that the author is admitted,
  // not the cold render, so follow the publish flash's own link (#867).
  await navigateInApp(
    page,
    () => page.locator('[data-test="permalink-link"]').click(),
    { url: permalink, ready: "article.j-post" },
  );
  await expect(page.locator("article h1")).toHaveText("Private Secret");

  // And it is absent from the author's public timeline for an anonymous viewer.
  const anonCtx = await tracedContext();
  try {
    const anonPage = await anonCtx.newPage();
    await goto(anonPage, `/~${author.username}`, { timeout: firstNav });
    await expect(anonPage.locator("body")).not.toContainText("Private Secret");
  } finally {
    await anonCtx.close();
  }
});

// ── Scenario 2: Subscribers ──────────────────────────────────────────────────

test("Subscribers post: visible after Subscribe, hidden again after Unsubscribe", async ({
  page,
  tracedContext,
}, testInfo) => {
  const firstNav = slowBrowserFirstNavigationTimeoutMs(testInfo, 20_000);

  const author = await signInAsNewUserKnown(page);
  const permalink = await publishWithBaseAudience(
    page,
    "Subscribers Only",
    "subscribers",
  );

  // A second user, in their own context for the whole scenario.
  const viewerCtx = await tracedContext();
  const viewerPage = await viewerCtx.newPage();
  try {
    await signInAsNewUserKnown(viewerPage);

    // Before subscribing: cannot see the post.
    await goto(viewerPage, permalink, { timeout: firstNav });
    await expect(viewerPage.locator(SEL.error)).toContainText("Post not found");

    // Subscribe via the author's profile page.
    allowSecondBoot(
      viewerPage,
      'the "Post not found" page the viewer is looking at links nowhere; the author\'s profile is where Subscribe lives',
    );
    await subscribeTo(viewerPage, author.username);

    // Now the subscriber can see it.
    allowSecondBoot(
      viewerPage,
      "re-reading the permalink through the server after subscribing is the assertion",
    );
    await goto(viewerPage, permalink);
    await expect(viewerPage.locator("article h1")).toHaveText(
      "Subscribers Only",
    );

    // Unsubscribe via the profile page.
    allowSecondBoot(
      viewerPage,
      "the permalink page links nowhere back to the author's profile, where Unsubscribe lives",
    );
    await unsubscribeFrom(viewerPage, author.username);

    // After unsubscribing the post is hidden again.
    allowSecondBoot(
      viewerPage,
      "re-reading the permalink through the server after unsubscribing is the assertion",
    );
    await goto(viewerPage, permalink);
    await expect(viewerPage.locator(SEL.error)).toContainText("Post not found");
  } finally {
    await viewerCtx.close();
  }
});

// ── Scenario 3: Named audience ───────────────────────────────────────────────
//
// Targeting model (verified from `audience_selection_to_targets` +
// `resolution_where`): a post's audience is the UNION of its targets — a viewer
// is admitted if they match ANY target. The editor picker expresses a named
// audience as independent Public, Subscribers, and Named targets; zero checked
// targets is Private. We target the Friends post as
// `[Subscribers, Named(Friends)]` and keep
// the excluded user Y OUTSIDE the subscriber set, so the audience gate is the
// sole reason Y is denied. X is an active subscriber added to Friends and is
// admitted; Y (not subscribed, not in Friends) is denied.

test("Named audience: assigned member sees a Friends post; an unassigned non-member does not", async ({
  page,
  tracedContext,
}, testInfo) => {
  const firstNav = slowBrowserFirstNavigationTimeoutMs(testInfo, 20_000);

  const author = await signInAsNewUserKnown(page);

  // X subscribes (so the author can add X to a named audience).
  const xCtx = await tracedContext();
  const xPage = await xCtx.newPage();
  const userX = await signInAsNewUserKnown(xPage);
  await subscribeTo(xPage, author.username);

  // Y registers but never subscribes — it is neither a subscriber nor a member.
  const yCtx = await tracedContext();
  const yPage = await yCtx.newPage();
  const userY = await signInAsNewUserKnown(yPage);

  // Author creates a "Friends" audience and adds only X.
  await goto(page, "/audiences");
  await page.fill('input[name="name"]', "Friends");
  await click(page, 'button:has-text("Create")');
  const friends = page.locator(".j-audience-item", { hasText: "Friends" });
  await expect(friends).toBeVisible();

  // X appears in the roster as a not-yet-member (with an "Add" button). Hold only
  // Friends' post-success members refetch and prove the mounted roster stays rendered.
  const friendsId = await friends
    .locator('input[name="audience_id"]')
    .inputValue();
  const xRow = friends
    .locator(".j-audience-members li")
    .filter({ hasText: userX.username });
  await expect(xRow.locator('button:has-text("Add")')).toBeVisible();
  const membersList = await friends
    .locator("ul.j-audience-members")
    .elementHandle();
  expect(membersList).not.toBeNull();
  let targetMemberFetches = 0;
  let releaseMembers!: () => void;
  const membersGate = new Promise<void>((resolve) => {
    releaseMembers = resolve;
  });
  await page.route("**/api/audiences/list_members", async (route) => {
    const audienceId = new URLSearchParams(
      route.request().postData() ?? "",
    ).get("audience_id");
    if (audienceId !== friendsId) return route.continue();
    targetMemberFetches += 1;
    await membersGate;
    await route.continue();
  });
  await xRow.locator('button:has-text("Add")').click();
  try {
    await expect.poll(() => targetMemberFetches).toBe(1);
    expect(await membersList!.evaluate((el) => el.isConnected)).toBe(true);
    await expect(xRow.locator('button:has-text("Add")')).toBeVisible();
    await expect(page.getByText("Loading members")).toHaveCount(0);
  } finally {
    releaseMembers();
  }
  // Once released, X's row shows a "Remove" button (the is-member state).
  await waitForSelector(
    page,
    `.j-audience-members li:has-text("${userX.username}") button:has-text("Remove")`,
  );
  await page.unroute("**/api/audiences/list_members");

  // The authenticated sidebar is the real in-app route to the full composer.
  await openComposerFromSidebar(page);
  await page.fill(SEL.postBody, "# Friends Post\n\nBody for Friends Post");
  await selectComposerAudience(page, "subscribers");
  await page
    .locator("label", { hasText: "Friends" })
    .locator('input[type="checkbox"]')
    .check();
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);
  await expect(page.locator(SEL.saveSummary)).toContainText("Post published.");
  const friendsPermalink = await page
    .locator('[data-test="permalink-link"]')
    .getAttribute("href");
  expect(friendsPermalink).toBeTruthy();

  // X (subscriber + Friends member) can see it.
  allowSecondBoot(
    xPage,
    "the author's profile page carries no link to another user's arbitrary permalink; X's admitted read must come from a fresh load",
  );
  await goto(xPage, friendsPermalink!);
  await expect(xPage.locator("article h1")).toHaveText("Friends Post");

  // Y (not subscribed, not in Friends) cannot.
  await goto(yPage, friendsPermalink!);
  await expect(yPage.locator(SEL.error)).toContainText("Post not found");
  await expect(yPage.locator("body")).not.toContainText("Friends Post");

  expect(userY.username).not.toEqual(userX.username);

  await xCtx.close();
  await yCtx.close();
});

// ── Scenario 4: Public + published feed ──────────────────────────────────────

test("Public post is visible to anonymous and appears in the feed; Subscribers post does not", async ({
  page,
  tracedContext,
}, testInfo) => {
  await seedConfigViaTool("site.base_url", "https://example.com");
  const firstNav = slowBrowserFirstNavigationTimeoutMs(testInfo, 20_000);

  const author = await signInAsNewUserKnown(page);

  const publicPermalink = await publishWithBaseAudience(
    page,
    "Public Broadcast",
    "public",
  );
  await navigateInApp(page, () => click(page, '.j-nav a[href="/app"]'), {
    url: "/app",
    ready: '.j-topbar h1:has-text("Home")',
  });
  await publishWithBaseAudience(
    page,
    "Feed Subscribers Only",
    "subscribers",
    true,
  );

  // Anonymous visitor sees the public post on its permalink.
  await expectPostVisible(
    tracedContext,
    publicPermalink,
    "Public Broadcast",
    firstNav,
  );

  // The published feed contains the Public post and excludes the Subscribers one.
  // The feed is eventually consistent, so poll until the public marker appears.
  //
  // The non-throwing variant deliberately: on timeout this test's own two
  // assertions produce a content diff against the last body actually served,
  // and the *second* one — that the subscribers-only post is absent — still
  // runs. A throwing wait would skip both and report a bare timeout; an empty
  // body would make that second assertion pass vacuously (#794).
  const feedUrl = `${BASE_URL}/~${author.username}/feed.atom`;
  const { body } = await fetchFeedSnapshot(
    page.request,
    feedUrl,
    "Public Broadcast",
  );
  expect(body, "feed contains the Public post").toContain("Public Broadcast");
  expect(body, "feed excludes the Subscribers-only post").not.toContain(
    "Feed Subscribers Only",
  );
});

// ── Subscription control without a session ───────────────────────────────────

test("anonymous profile view causes no server error and shows no subscription control", async ({
  page,
  user,
  firstNav,
}) => {
  const serverErrors: string[] = [];
  page.on("response", (response) => {
    if (response.status() >= 500) {
      serverErrors.push(`${response.status()} ${response.url()}`);
    }
  });
  const subscriptionCheck = page.waitForResponse((response) =>
    response.url().endsWith("/api/subscriptions/is_subscribed"),
  );
  const sessionCheck = page.waitForResponse((response) =>
    response.url().endsWith("/api/auth/get_session"),
  );

  await goto(page, `/~${user.username}`, { timeout: firstNav });

  expect(await (await subscriptionCheck).json()).toBe(false);
  expect(await (await sessionCheck).json()).toBeNull();
  await expect(page.locator(SEL.topbarHeading)).toBeVisible();
  // Let the page paint both answers, or the absence checks could pass before it.
  await page.evaluate(
    () =>
      new Promise<void>((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
      ),
  );
  await expect(page.getByRole("button", { name: "Subscribe" })).toHaveCount(0);
  await expect(page.locator(SEL.error)).toHaveCount(0);
  expect(serverErrors).toEqual([]);
});

test("the subscription control disappears when the session check clears a stale marker", async ({
  page,
  user,
  firstNav,
}) => {
  await page.addInitScript(() => {
    localStorage.setItem(
      "jaunder_auth",
      JSON.stringify({ username: "stale-user" }),
    );
  });
  // Holding the session check keeps the marker's viewer current while the
  // subscription check paints, so only a later repaint can hide the control.
  const releaseSession = await stallServerFn(page, "auth/get_session");

  await goto(page, `/~${user.username}`, { timeout: firstNav });
  const subscribe = page.getByRole("button", { name: "Subscribe" });
  await expect(subscribe).toBeVisible();

  releaseSession();
  await expect(subscribe).toHaveCount(0);
  await expect(page.locator(SEL.error)).toHaveCount(0);
});
