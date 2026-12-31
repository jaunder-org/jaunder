import type { Locator, Page } from "@playwright/test";
import {
  test,
  expect,
  slowBrowserFirstNavigationTimeoutMs,
  slowBrowserTimeoutMs,
  setTestBudget,
} from "./fixtures";
import {
  BASE_URL,
  goto,
  click,
  waitForSelector,
  signInAsNewUser,
  failServerFn,
  stallServerFn,
  expectFlash,
} from "./helpers";
import { createPerfProbe } from "./perf";
import { seedConfigViaTool, seedPostsViaTool } from "./seed";
import { SEL } from "./selectors";
import {
  composePost,
  createPostViaApi,
  expectRenderedFormat,
  followPermalink,
  FORMAT_PROBE_BODY,
  openEditor,
  openComposerControl,
  openComposerFromSidebar,
  openPostActions,
  selectComposerAudience,
  scrollHomeTo,
} from "./posts";
import { openAreaDestination } from "./settings-areas";
import { navigateInApp } from "./navigate";
import { mintAppPassword } from "./sessions";
import { allowSecondBoot } from "./bootBudget";
import {
  setSeededSiteAppearance,
  signInAsVisualUser,
  expectVisual,
  expectVisualRegion,
} from "./visual";
import { expectAccessible } from "./accessibility";
import {
  conformanceThemePackage,
  publishAndSelectTheme,
} from "./theme-helpers";

const TIMELINE_PAGE_SIZE = 50;
const TIMELINE_OVERFLOW_COUNT = 1;
const LOCAL_TIMELINE_AUTHOR_COUNT = 26;
const HOME_POST_SELF_COUNT = 51;
const HOME_POST_OTHER_COUNT = 2;

async function openPostFromDrafts(page: Page, title: string): Promise<string> {
  await navigateInApp(page, () => click(page, '.j-nav a[href="/drafts"]'), {
    url: "/drafts",
    ready: '.j-topbar h1:has-text("Drafts")',
  });
  const row = page.locator("li", { hasText: title });
  await expect(row).toBeVisible();
  const permalinkLink = row.locator('a:has-text("Permalink")');
  const permalinkHref = await permalinkLink.getAttribute("href");
  expect(
    permalinkHref,
    `draft row for "${title}" has no permalink`,
  ).toBeTruthy();
  await navigateInApp(page, () => permalinkLink.click(), {
    url: permalinkHref!,
    ready: "article.j-post",
  });
  return openEditor(page);
}

/// #2253: inline code (Org `~x~`/`=x=`, Markdown backticks) uses the same
/// monospace font as a code block, not the surrounding prose font.
async function expectInlineCodeMonospace(body: Locator): Promise<void> {
  const inline = body.locator("p code", { hasText: "inline_code()" });
  await expect(inline).toBeVisible();
  const fonts = await inline.evaluate((element) => ({
    inline: getComputedStyle(element).fontFamily,
    prose: getComputedStyle(element.closest("p")!).fontFamily,
    block: getComputedStyle(
      element.closest(".j-post-body")!.querySelector("pre")!,
    ).fontFamily,
  }));
  expect(fonts.inline).toBe(fonts.block);
  expect(fonts.inline).not.toBe(fonts.prose);
}

async function openPostFromScheduled(page: Page, title: string): Promise<void> {
  if (new URL(page.url()).pathname !== "/scheduled") {
    await navigateInApp(
      page,
      () => click(page, '.j-nav a[href="/scheduled"]'),
      {
        url: "/scheduled",
        ready: '[data-test="scheduled-list"], [data-test="scheduled-empty"]',
      },
    );
  }
  const row = page.locator('[data-test="scheduled-row"]', { hasText: title });
  await expect(row).toBeVisible();
  const editHref = await row
    .locator('[data-test="scheduled-edit-link"]')
    .getAttribute("href");
  expect(
    editHref,
    `scheduled row for "${title}" has no edit link`,
  ).toBeTruthy();
  await navigateInApp(
    page,
    () => row.locator('[data-test="scheduled-edit-link"]').click(),
    {
      url: editHref!,
      ready: SEL.postBody,
    },
  );
}

async function applyPublicationTime(
  page: Page,
  localDateTime: string,
): Promise<void> {
  const [date, time] = localDateTime.split("T");
  await openComposerControl(page, "Publish");
  await page.getByRole("button", { name: "Set publication time…" }).click();
  await page.locator('input[name="publish_date"]').fill(date!);
  await page.locator('input[name="publish_time"]').fill(time!);
  await page.getByRole("button", { name: "Apply" }).click();
}

test("authenticated user can create a post through the UI", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");

  await expect(page.locator(SEL.topbarHeading)).toHaveText("New post");
  // #58: a fresh author has a successfully loaded, genuinely empty named-audience
  // list. The empty-state copy proves that Ready([]), rather than Loading or Failed,
  // is what authorizes this ordinary publish flow.
  await openComposerControl(page, "Share with");
  await expect(page.getByText("No named audiences.")).toBeVisible();
  await page.fill(SEL.postBody, "# Playwright Post\n\n**browser**");
  await expect(page.locator(SEL.publishButton("true"))).toBeEnabled();
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);

  await expect(page.locator(SEL.saveSummary)).toContainText("Post published.");
  await expect(page.locator(SEL.saveSummary)).toContainText(
    "Slug: playwright-post",
  );
});

test("published Org source blocks are distinct and readable on narrow screens", async ({
  page,
  registeredPage,
  tracedContext,
}, testInfo) => {
  await seedConfigViaTool("site.title", "Jaunder");
  // Rendering is the subject; arrange the Post before its cold permalink entry.
  const { post_id, permalink } = await createPostViaApi(page, {
    body: "#+TITLE: Code sample\n\nIntro paragraph.\n\nCall ~inline_code()~ here.\n\n#+begin_src emacs-lisp\n;; source line\n(use-package consult\n  :after (project)\n  :bind (([remap switch-to-buffer] . consult-buffer)))\n#+end_src\n\nOutro paragraph.",
    format: "org",
    audience: "public",
    publish: true,
  });
  await registeredPage(permalink);
  // Only the fetched PostCard has this ID; the projector seed can share its text.
  const post = page.locator(`#j-post-${post_id}`);
  await expect(post).toBeVisible();
  const body = post.locator(".j-post-body");
  await expect(body).toContainText("Intro paragraph.");
  await expect(body).toContainText("Outro paragraph.");
  const code = body.locator("pre");
  await expect(code).toContainText("(use-package consult");
  await expect(code.locator('span[class^="j-syn-"]').first()).toBeVisible();
  // A plain <pre> preserves whitespace but is otherwise indistinguishable from prose.
  await expect(code).toHaveCSS("overflow-x", "auto");
  await expect(code).toHaveCSS("background-color", /.+/);
  await expect(code).not.toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
  await expect(code).toHaveCSS("padding", /.+/);
  await expect(code).not.toHaveCSS("padding", "0px");
  await expectInlineCodeMonospace(body);
  await page.setViewportSize({ width: 390, height: 844 });
  const geometry = await code.evaluate((element) => ({
    codeWidth: element.getBoundingClientRect().width,
    postWidth: element.closest(".j-post-body")!.getBoundingClientRect().width,
    scrollWidth: element.scrollWidth,
    viewport: document.documentElement.clientWidth,
    pageWidth: document.documentElement.scrollWidth,
  }));
  expect(geometry.codeWidth).toBeLessThanOrEqual(geometry.postWidth);
  expect(geometry.scrollWidth).toBeGreaterThan(geometry.codeWidth);
  expect(geometry.pageWidth).toBeLessThanOrEqual(geometry.viewport);

  await navigateInApp(page, () => click(page, '.j-nav a[href="/app"]'), {
    url: "/app",
    ready: '.j-topbar h1:has-text("Home")',
  });
  const homeBody = page.locator(
    'article.j-post:has-text("Code sample") .j-post-body',
  );
  const homeCode = homeBody.locator("pre");
  await expect(homeCode).toContainText("(use-package consult");
  await expect(homeCode.locator('span[class^="j-syn-"]').first()).toBeVisible();
  await expect(homeCode).toHaveCSS("background-color", /.+/);
  await expect(homeCode).not.toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
  await expectInlineCodeMonospace(homeBody);

  const anonymous = await tracedContext();
  try {
    const publicPage = await anonymous.newPage();
    await goto(publicPage, permalink, {
      timeout: slowBrowserFirstNavigationTimeoutMs(testInfo, 20_000),
    });
    const publicCode = publicPage.locator(".j-post-body pre");
    await expect(publicCode).toContainText("(use-package consult");
    await expect(
      publicCode.locator('span[class^="j-syn-"]').first(),
    ).toBeVisible();
    await expect(publicCode).toHaveCSS("background-color", /.+/);
    await expect(publicCode).not.toHaveCSS(
      "background-color",
      "rgba(0, 0, 0, 0)",
    );
    await expectInlineCodeMonospace(publicPage.locator(".j-post-body"));
    await navigateInApp(
      publicPage,
      () => click(publicPage, '.j-nav a[href="/"]'),
      { url: "/", ready: '.j-topbar h1:has-text("Jaunder")' },
    );
    const localCode = publicPage.locator(`#j-post-${post_id} .j-post-body pre`);
    await expect(localCode).toContainText("(use-package consult");
    await expect(
      localCode.locator('span[class^="j-syn-"]').first(),
    ).toBeVisible();
    await expect(localCode).toHaveCSS("background-color", /.+/);
    await expect(localCode).not.toHaveCSS(
      "background-color",
      "rgba(0, 0, 0, 0)",
    );
  } finally {
    await anonymous.close();
  }
});

for (const fixture of [
  {
    name: "Org Haskell",
    format: "org",
    body: '#+TITLE: Haskell token proof\n\n#+begin_src haskell\ngreeting :: String\ngreeting = "hello"\n#+end_src\n',
    code: 'greeting = "hello"',
  },
  {
    name: "Markdown Emacs Lisp",
    format: "markdown",
    body: '# Emacs Lisp token proof\n\n```elisp\n(message "hello")\n```\n',
    code: '(message "hello")',
  },
  {
    name: "Markdown Haskell",
    format: "markdown",
    body: '# Haskell token proof\n\n```hs\ngreeting :: String\ngreeting = "hello"\n```\n',
    code: 'greeting = "hello"',
  },
  {
    name: "Markdown Rust",
    format: "markdown",
    body: '# Rust token proof\n\n```rust\nfn greet() { println!("hello"); }\n```\n',
    code: 'fn greet() { println!("hello"); }',
  },
] as const) {
  test(`${fixture.name} tokens appear on public, Local, and Home`, async ({
    page,
    registeredPage,
    tracedContext,
  }, testInfo) => {
    await seedConfigViaTool("site.title", "Jaunder");
    setTestBudget(90_000);
    // Token rendering needs a saved Post, not a composer interaction.
    const { permalink } = await createPostViaApi(page, {
      body: fixture.body,
      format: fixture.format,
      audience: "public",
      publish: true,
    });
    await registeredPage(permalink);
    const code = page.locator(".j-post-body pre code");
    await expect(code).toContainText(fixture.code);
    await expect(code.locator('span[class^="j-syn-"]').first()).toBeVisible();

    await navigateInApp(page, () => click(page, '.j-nav a[href="/app"]'), {
      url: "/app",
      ready: '.j-topbar h1:has-text("Home")',
    });
    const homeCode = page.locator("article.j-post pre code", {
      hasText: fixture.code,
    });
    await expect(
      homeCode.locator('span[class^="j-syn-"]').first(),
    ).toBeVisible();

    const anonymous = await tracedContext();
    try {
      const publicPage = await anonymous.newPage();
      await goto(publicPage, permalink, {
        timeout: slowBrowserFirstNavigationTimeoutMs(testInfo, 20_000),
      });
      await expect(
        publicPage
          .locator('.j-post-body pre code span[class^="j-syn-"]')
          .first(),
      ).toBeVisible();
      await navigateInApp(
        publicPage,
        () => click(publicPage, '.j-nav a[href="/"]'),
        {
          url: "/",
          ready: '.j-topbar h1:has-text("Jaunder")',
        },
      );
      const localCode = publicPage.locator("article.j-post pre code", {
        hasText: fixture.code,
      });
      await expect(
        localCode.locator('span[class^="j-syn-"]').first(),
      ).toBeVisible();
    } finally {
      await anonymous.close();
    }
  });
}

test("code roles stay scoped and themeable on permalink, Home and Local", async ({
  registeredPage,
  tracedContext,
}, testInfo) => {
  await seedConfigViaTool("site.title", "Jaunder");
  setTestBudget(90_000);
  const page = await registeredPage("/posts/new");
  const summary = await composePost(page, {
    body: '#+TITLE: Semantic call proof\n\n#+begin_src elisp\n;; comment\n(message "hello")\n\'(quoted-data 1)\n#+end_src',
    format: "org",
    audience: "public",
    publish: true,
  });
  await followPermalink(page, summary);
  const permalink = new URL(page.url()).pathname;
  const call = page.locator(".j-post-body pre code .j-syn-function-call", {
    hasText: "message",
  });
  await expect(call).toHaveText("message");
  await expect(
    page.locator(".j-post-body pre code .j-syn-comment"),
  ).toContainText("comment");
  await expect(
    page.locator(".j-post-body pre code .j-syn-string"),
  ).toContainText('"hello"');
  await expect(
    page.locator(".j-post-body pre code .j-syn-function-call", {
      hasText: "quoted-data",
    }),
  ).toHaveCount(0);
  const forged = await createPostViaApi(page, {
    format: "html",
    body: '<p><span class="j-syn-function-call" style="color:red" onclick="alert(1)">outside</span></p><pre><code><span class="j-syn-function-call">inside</span></code></pre><p><span class="j-syn-unknown">unsupported</span></p>',
  });

  const theme = conformanceThemePackage();
  theme.stylesheet += "\n:root { --j-syn-function-call: #573c8b; }";
  await publishAndSelectTheme(page, theme);

  await navigateInApp(page, () => click(page, '.j-nav a[href="/app"]'), {
    url: "/app",
    ready: '.j-topbar h1:has-text("Home")',
  });
  const homeCall = page
    .locator("article.j-post", { hasText: "Semantic call proof" })
    .locator("pre code .j-syn-function-call", { hasText: "message" });
  await expect(homeCall).toBeVisible();
  expect(
    await homeCall.evaluate((node) => getComputedStyle(node).color),
  ).not.toBe("rgb(87, 60, 139)");
  await expectAccessible(page);

  const anonymous = await tracedContext();
  try {
    const publicPage = await anonymous.newPage();
    await publicPage.setViewportSize({ width: 390, height: 844 });
    await goto(publicPage, permalink, {
      timeout: slowBrowserFirstNavigationTimeoutMs(testInfo, 20_000),
    });
    await expect(publicPage.locator(".j-root")).toHaveAttribute(
      "data-theme",
      "custom",
    );
    const publicCall = publicPage.locator(
      ".j-post-body pre code .j-syn-function-call",
      {
        hasText: "message",
      },
    );
    await expect(publicCall).toHaveText("message");
    expect(
      await publicCall.evaluate((node) => getComputedStyle(node).color),
    ).toBe("rgb(87, 60, 139)");
    const geometry = await publicPage
      .locator(".j-post-body pre")
      .evaluate((pre) => ({
        viewport: document.documentElement.clientWidth,
        page: document.documentElement.scrollWidth,
        scroll: pre.scrollWidth,
      }));
    expect(geometry.page).toBeLessThanOrEqual(geometry.viewport);
    expect(geometry.scroll).toBeLessThanOrEqual(geometry.viewport);
    await navigateInApp(
      publicPage,
      () => click(publicPage, '.j-nav a[href="/"]'),
      { url: "/", ready: '.j-topbar h1:has-text("Jaunder")' },
    );
    await expect(
      publicPage
        .locator("article.j-post", { hasText: "Semantic call proof" })
        .locator("pre code .j-syn-function-call", { hasText: "message" }),
    ).toBeVisible();

    const forgedPage = await anonymous.newPage();
    await goto(forgedPage, forged.permalink, {
      timeout: slowBrowserFirstNavigationTimeoutMs(testInfo, 20_000),
    });
    const outside = forgedPage.locator(".j-post-body p .j-syn-function-call", {
      hasText: "outside",
    });
    await expect(outside).toHaveAttribute("class", "j-syn-function-call");
    await expect(outside).not.toHaveAttribute("style");
    await expect(outside).not.toHaveAttribute("onclick");
    const colors = await outside.evaluate((node) => ({
      outside: getComputedStyle(node).color,
      parent: getComputedStyle(node.parentElement!).color,
    }));
    expect(colors.outside).toBe(colors.parent);
    await expect(forgedPage.locator(".j-post-body .j-syn-unknown")).toHaveCount(
      0,
    );
    await expect(
      forgedPage.locator(".j-post-body pre code .j-syn-function-call"),
    ).toHaveText("inside");
  } finally {
    await anonymous.close();
  }
});

test("published Markdown shortcodes render responsive provider embeds", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  const source = "{{< youtube dQw4w9WgXcQ >}}";

  const summary = await composePost(page, { body: source, publish: true });
  await expect(summary).toContainText("Post published.");
  await followPermalink(page, summary);

  const embed = page.locator(".j-provider-embed-youtube");
  const frame = embed.locator(".j-provider-embed-frame");
  const player = frame.locator("iframe");
  await expect(player).toHaveAttribute(
    "src",
    "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ",
  );
  await expect(
    embed.getByRole("link", { name: "Watch on YouTube" }),
  ).toHaveAttribute("href", "https://www.youtube.com/watch?v=dQw4w9WgXcQ");

  for (const viewport of [
    { width: 1280, height: 900 },
    { width: 390, height: 844 },
  ]) {
    await page.setViewportSize(viewport);
    const geometry = await frame.evaluate((element) => {
      const frame = element.getBoundingClientRect();
      const post = element.closest(".j-post-body")!.getBoundingClientRect();
      return {
        height: frame.height,
        postWidth: post.width,
        width: frame.width,
      };
    });
    expect(geometry.width).toBeLessThanOrEqual(geometry.postWidth);
    expect(geometry.width / geometry.height).toBeCloseTo(16 / 9, 2);
  }
});

test("post create surfaces use textual draft and disclosed Media actions", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  const expectApprovedActions = async (scope: Locator): Promise<void> => {
    await expect(scope).toBeVisible();
    await scope.locator(SEL.postBody).fill("Approved actions");
    const media = scope.getByRole("button", { name: /Media None/ });
    await media.click();
    await expect(media).toHaveAttribute("aria-expanded", "true");
    const takePhoto = scope.getByRole("button", { name: "Take photo" });
    const chooseFile = scope.getByRole("button", { name: "Choose file" });
    const saveDraft = scope.locator(SEL.publishButton("false"));

    await expect(takePhoto).toBeVisible();
    await expect(takePhoto).toHaveText("Take photo");
    await expect(takePhoto.locator("svg")).toHaveCount(0);
    await expect(takePhoto.locator('[role="tooltip"]')).toHaveCount(0);
    await expect(chooseFile).toBeVisible();
    await expect(chooseFile).toHaveText("Choose file");
    await expect(chooseFile.locator("svg")).toHaveCount(0);
    await expect(chooseFile.locator('[role="tooltip"]')).toHaveCount(0);

    await expect(saveDraft).toHaveText("Save draft");
    await expect(saveDraft.locator("svg")).toHaveCount(0);
    await expect(saveDraft.locator('[role="tooltip"]')).toHaveCount(0);
  };

  await expectApprovedActions(page.locator(".j-compose-grid"));
  await navigateInApp(page, () => click(page, 'a[href="/app"]'), {
    url: "/app",
    ready: ".j-composer",
  });
  await expectApprovedActions(page.locator(".j-composer"));
});

test("composer keeps filled body actions before a container-responsive controls rail", async ({
  registeredPage,
}) => {
  await seedConfigViaTool("posts.default_audience", "private");
  const page = await registeredPage("/posts/new");

  const expectApprovedMarkup = async (grid: Locator): Promise<void> => {
    const body = grid.locator(":scope > .j-compose-body");
    const rail = grid.locator(":scope > .j-compose-aside");
    await expect(body).toHaveCount(1);
    await expect(rail).toHaveCount(1);
    await expect(body.locator(":scope > .j-composer-field")).toHaveCount(1);
    await expect(body.locator(":scope > .j-composer-toolbar")).toHaveCount(1);
    await expect(body.locator(":scope > .j-post-editor-panel")).toHaveCount(0);
    expect(
      await body
        .locator(":scope > *")
        .evaluateAll((children) => children.map((child) => child.className)),
    ).toEqual(["j-composer-field", "j-composer-toolbar"]);
    const bodyField = body.locator(":scope > label.j-composer-field");
    await expect(
      bodyField.locator(":scope > .j-form-label + textarea[name='body']"),
    ).toHaveCount(1);
    expect(
      await rail
        .locator(":scope > .j-composer-details, :scope > .j-composer-controls")
        .evaluateAll((sections) =>
          sections.map((section) => section.className),
        ),
    ).toEqual(["j-composer-details", "j-composer-controls"]);
    await expect(rail.locator("h2")).toHaveCount(0);
    expect(
      await rail
        .locator(".j-composer-details > .j-form-field > .j-form-label")
        .allTextContents(),
    ).toEqual(["Tags", "Summary"]);
    const disclosures = rail.locator(".j-composer-control-summary");
    await expect(disclosures).toHaveCount(5);
    expect(
      (await disclosures.allTextContents()).map((text) =>
        text.replace("⌄", "").trim().replace(/\s+/g, " "),
      ),
    ).toEqual([
      "MediaNone",
      "FormatMarkdown",
      "Slugauto",
      "PublishNow",
      "Share withPrivate",
    ]);
    expect(
      await disclosures
        .locator(".j-composer-control-label")
        .evaluateAll((labels) =>
          labels.every((label) => label.scrollWidth <= label.clientWidth),
        ),
    ).toBe(true);
    expect(
      await disclosures.evaluateAll((buttons) =>
        buttons.map((button) => button.getAttribute("aria-expanded")),
      ),
    ).toEqual(["false", "false", "false", "false", "false"]);
    await expect(
      rail.getByText("Choose who can see this post.", { exact: false }),
    ).toHaveCount(0);
    await expect(
      rail.getByText("Format controls how Jaunder interprets the Body.", {
        exact: true,
      }),
    ).toHaveCount(0);
    const fieldLabelStyles = await grid
      .locator(".j-form-label")
      .evaluateAll((labels) =>
        labels.map((label) => {
          const style = getComputedStyle(label);
          return {
            fontSize: style.fontSize,
            fontWeight: style.fontWeight,
            letterSpacing: style.letterSpacing,
            textTransform: style.textTransform,
          };
        }),
      );
    expect(fieldLabelStyles).not.toHaveLength(0);
    for (const style of fieldLabelStyles) {
      expect(style).toMatchObject({
        fontSize: "12px",
        fontWeight: "600",
        letterSpacing: "0.4px",
      });
      expect(style.textTransform).not.toBe("uppercase");
    }
    const summary = rail.locator('textarea[name="summary"]');
    await expect(summary).toHaveCSS("height", "44px");
  };
  const expectFilledActions = async (scope: Locator): Promise<void> => {
    const actions = scope.locator(".j-composer-toolbar .j-btn");
    await expect(actions).toHaveCount(2);
    const widths = await actions.evaluateAll((buttons) =>
      buttons.map((button) => button.getBoundingClientRect().width),
    );
    expect(Math.abs(widths[0]! - widths[1]!)).toBeLessThan(1);
  };
  const expectStackedWithoutClipping = async (grid: Locator): Promise<void> => {
    await expect
      .poll(async () =>
        grid.evaluate((element) => {
          const body = element
            .querySelector(".j-compose-body")!
            .getBoundingClientRect();
          const aside = element
            .querySelector(".j-compose-aside")!
            .getBoundingClientRect();
          return {
            stacked: aside.top >= body.bottom - 1,
            clipped: element.scrollWidth > element.clientWidth + 1,
          };
        }),
      )
      .toEqual({ stacked: true, clipped: false });
  };

  const container = page.locator(".j-main");
  const grid = page.locator(".j-compose-grid");
  await container.evaluate((element) => {
    const container = element as HTMLElement;
    container.style.alignSelf = "flex-start";
    container.style.flex = "none";
    container.style.width = "960px";
  });
  await expect
    .poll(async () =>
      grid.evaluate((element) => getComputedStyle(element).gridTemplateColumns),
    )
    .toMatch(/640px 320px/);
  await expectApprovedMarkup(grid);
  await expectFilledActions(grid);

  const formatDisclosure = grid.getByRole("button", {
    name: /Format Markdown/,
  });
  const audienceDisclosure = grid.getByRole("button", {
    name: /Share with Private/,
  });
  await formatDisclosure.click();
  await expect(formatDisclosure).toHaveAttribute("aria-expanded", "true");
  await expect(grid.getByRole("button", { name: "Org" })).toBeVisible();
  await audienceDisclosure.click();
  await expect(formatDisclosure).toHaveAttribute("aria-expanded", "false");
  await expect(audienceDisclosure).toHaveAttribute("aria-expanded", "true");
  await expect(grid.getByLabel("Share with", { exact: true })).toBeVisible();

  const summary = grid.locator('textarea[name="summary"]');
  await summary.focus();
  await expect(summary).toHaveCSS("min-height", "96px");
  await summary.fill("Compact summary");
  await page.locator('textarea[name="body"]').focus();
  await expect(summary).toHaveCSS("min-height", "96px");

  await container.evaluate((element) => {
    (element as HTMLElement).style.width = "800px";
  });
  const order = await grid
    .locator("textarea, button, aside")
    .evaluateAll((elements) =>
      elements.map(
        (element) =>
          element.tagName + ":" + (element.getAttribute("name") ?? ""),
      ),
    );
  expect(order.indexOf("ASIDE:")).toBeGreaterThan(
    order.findIndex((item) => item === "BUTTON:publish"),
  );
  await expectStackedWithoutClipping(grid);

  await container.evaluate((element) => {
    (element as HTMLElement).style.width = "375px";
  });
  await expectStackedWithoutClipping(grid);

  await container.evaluate((element) => {
    (element as HTMLElement).style.width = "340px";
  });
  await expectStackedWithoutClipping(grid);
  await expect
    .poll(async () =>
      grid
        .locator(".j-composer-controls")
        .evaluate(
          (element) =>
            getComputedStyle(element).gridTemplateColumns.split(" ").length,
        ),
    )
    .toBe(1);

  await navigateInApp(page, () => click(page, 'a[href="/app"]'), {
    url: "/app",
    ready: ".j-composer",
  });
  const inlineContainer = page.locator(".j-composer");
  const inlineGrid = inlineContainer.locator(".j-composer-layout");
  await inlineContainer.evaluate((element) => {
    const container = element as HTMLElement;
    container.style.alignSelf = "flex-start";
    container.style.width = "960px";
  });
  await expect
    .poll(async () =>
      inlineGrid.evaluate(
        (element) => getComputedStyle(element).gridTemplateColumns,
      ),
    )
    .toMatch(/640px 320px/);
  await expectApprovedMarkup(inlineGrid);
  await expectFilledActions(inlineGrid);

  await inlineContainer.evaluate((element) => {
    (element as HTMLElement).style.width = "800px";
  });
  await expectStackedWithoutClipping(inlineGrid);
});

test("loaded edit controls remain coherent in wide and mobile layouts", async ({
  page,
  registeredPage,
}) => {
  const { post_id } = await createPostViaApi(page, {
    body: "# Populated edit layout\n\nBody",
    tags: ["layout", "populated"],
    audience: "private",
    publish: false,
    slug: "populated-edit-layout",
  });
  await registeredPage(`/posts/${post_id}/edit`);

  const grid = page.locator(".j-compose-grid");
  await expect(grid.locator(SEL.postBody)).toHaveValue(
    /^# Populated edit layout\n\nBody\n?$/,
  );
  await page.locator(SEL.postSummary).fill("A populated summary");
  await expect(
    grid.locator('.j-tag-chip-label:has-text("#layout")'),
  ).toBeVisible();
  const audienceSummary = grid
    .locator(".j-composer-control-summary")
    .filter({ hasText: "Share with" });
  await expect(audienceSummary).toContainText("Private");
  await audienceSummary.click();
  const audienceChoices = grid.getByRole("group", { name: "Share with" });
  await expect(
    audienceChoices.getByRole("checkbox", { name: "Public" }),
  ).not.toBeChecked();
  await expect(
    audienceChoices.getByRole("checkbox", { name: "Subscribers" }),
  ).not.toBeChecked();
  await expect(grid.locator('input[name="slug_override"]')).toHaveValue(
    "populated-edit-layout",
  );

  const actions = grid.locator(".j-composer-toolbar .j-btn");
  await expect(actions).toHaveCount(2);
  const widths = await actions.evaluateAll((buttons) =>
    buttons.map((button) => button.getBoundingClientRect().width),
  );
  expect(Math.abs(widths[0]! - widths[1]!)).toBeLessThan(1);

  await page.locator(".j-main").evaluate((element) => {
    const container = element as HTMLElement;
    container.style.alignSelf = "flex-start";
    container.style.flex = "none";
    container.style.width = "375px";
  });
  await expect
    .poll(async () =>
      grid.evaluate((element) => {
        const body = element
          .querySelector(".j-compose-body")!
          .getBoundingClientRect();
        const aside = element
          .querySelector(".j-compose-aside")!
          .getBoundingClientRect();
        return {
          stacked: aside.top >= body.bottom - 1,
          clipped: element.scrollWidth > element.clientWidth + 1,
        };
      }),
    )
    .toEqual({ stacked: true, clipped: false });
  await expect(grid.getByLabel("Summary", { exact: true })).toHaveValue(
    "A populated summary",
  );
});

test("Post headers use the current display name with a handle-only fallback", async ({
  page,
}, testInfo) => {
  const username = await signInAsNewUser(page);
  await goto(page, "/profile", {
    timeout: slowBrowserFirstNavigationTimeoutMs(testInfo, 15_000),
  });
  await createPostViaApi(page, {
    body: "# Identity Header\n\nExisting Post body",
  });

  await navigateInApp(page, () => click(page, 'a[href="/app"]'), {
    url: "/app",
    ready: "article.j-post",
  });
  let post = page.locator("article.j-post", { hasText: "Identity Header" });
  const emptyName = post.locator('[data-jaunder-part="author-name"]');
  await expect(emptyName).toHaveCount(1);
  await expect(emptyName).toBeHidden();
  await expect(emptyName).toHaveText("");
  await expect(post.locator('[data-jaunder-part="author-handle"]')).toHaveText(
    `@${username}`,
  );

  await openAreaDestination(page, "/settings", {
    url: "/profile",
    ready: 'button:has-text("Update Profile")',
  });
  await page.fill('input[name="display_name"]', "Ada Lovelace");
  let updated = page.waitForResponse((response) =>
    response.url().includes("profile/update"),
  );
  await click(page, 'button:has-text("Update Profile")');
  expect((await updated).ok()).toBe(true);

  await navigateInApp(page, () => click(page, 'a[href="/app"]'), {
    url: "/app",
    ready: "article.j-post",
  });
  post = page.locator("article.j-post", { hasText: "Identity Header" });
  await expect(post.locator('[data-jaunder-part="author-name"]')).toHaveText(
    "Ada Lovelace",
  );
  await expect(post.locator('[data-jaunder-part="author-handle"]')).toHaveText(
    `@${username}`,
  );

  await openAreaDestination(page, "/settings", {
    url: "/profile",
    ready: 'button:has-text("Update Profile")',
  });
  await page.fill('input[name="display_name"]', "Grace Hopper");
  updated = page.waitForResponse((response) =>
    response.url().includes("profile/update"),
  );
  await click(page, 'button:has-text("Update Profile")');
  expect((await updated).ok()).toBe(true);

  allowSecondBoot(
    page,
    "a fresh Home published-Posts load proves an existing Post reads the updated current Display Name rather than a Post snapshot",
  );
  await goto(page, "/app", {
    timeout: slowBrowserTimeoutMs(testInfo, 15_000),
  });
  post = page.locator("article.j-post", { hasText: "Identity Header" });
  await expect(post.locator('[data-jaunder-part="author-name"]')).toHaveText(
    "Grace Hopper",
  );
  await expect(post.locator('[data-jaunder-part="author-handle"]')).toHaveText(
    `@${username}`,
  );
});

// #77: the full leading Org metadata block is normalized at the write boundary,
// while the form's explicit lifecycle remains authoritative. The editor
// reconstructs the saved title, but does not duplicate other recognized headers.
test("Org header metadata round-trips through the composer as canonical source", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  const title = "Browser Org header title";
  const summary = "Browser Org header description";
  const unknownDirective = "#+AUTHOR: Browser compatibility";

  await openComposerControl(page, "Format");
  await click(page, SEL.formatButton("Org"));
  await page.fill(
    SEL.postBody,
    `#+TITLE: ${title}
#+DESCRIPTION: ${summary}
#+KEYWORDS: browserorgone, browserorgtwo
#+PROPERTY: JAUNDER_STATUS published
${unknownDirective}

Canonical Org body`,
  );

  // The explicit "Save draft" control is structured lifecycle presence, so it
  // must override the otherwise-valid header request to publish.
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await waitForSelector(page, SEL.saveSummary);

  await followPermalink(page, page.locator(SEL.saveSummary));
  await expect(page.locator("article .j-post-title")).toHaveText(title);
  await expect(page.locator("article.j-post")).toContainText(summary);

  await openEditor(page);
  await expect(page.locator(SEL.postSummary)).toHaveValue(summary);
  await expect(
    page.locator('.j-tag-chip-label:has-text("#browserorgone")'),
  ).toBeVisible();
  await expect(
    page.locator('.j-tag-chip-label:has-text("#browserorgtwo")'),
  ).toBeVisible();

  const canonicalBody = page.locator(SEL.postBody);
  await expect(canonicalBody).toHaveValue(new RegExp(`^#\\+TITLE: ${title}`));
  const canonicalSource = await canonicalBody.inputValue();
  expect(canonicalSource).toContain(unknownDirective);
  expect(canonicalSource).not.toContain("#+DESCRIPTION:");
  expect(canonicalSource).not.toContain("#+KEYWORDS:");
  expect(canonicalSource).not.toContain("#+PROPERTY: JAUNDER_STATUS");
  expect(canonicalSource).toContain("Canonical Org body");
});

test("editing an Org Post preserves, changes, and removes its title", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  const summary = await composePost(page, {
    body: "#+TITLE: First line\n\nOrg body",
    format: "org",
    publish: false,
  });
  await followPermalink(page, summary);
  await openEditor(page);
  const body = page.locator(SEL.postBody);
  const original = "#+TITLE: First line\n\nOrg body\n";
  await expect(body).toHaveValue(original);

  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await followPermalink(page, page.locator(SEL.saveSummary));
  await expect(page.locator("article .j-post-title")).toContainText(
    "First line",
  );
  await openEditor(page);
  await expect(body).toHaveValue(original);

  await page.fill(SEL.postBody, "#+TITLE: Changed title\nOrg body");
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await followPermalink(page, page.locator(SEL.saveSummary));
  await expect(page.locator("article .j-post-title")).toHaveText(
    "Changed title",
  );
  await openEditor(page);
  await expect(body).toHaveValue("#+TITLE: Changed title\n\nOrg body\n");

  await page.fill(SEL.postBody, "Org body");
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await followPermalink(page, page.locator(SEL.saveSummary));
  await expect(page.locator("article .j-post-title")).toHaveCount(0);
  await openEditor(page);
  await expect(body).toHaveValue("Org body\n");
});

test("removing an Org editor projection then switching format keeps authored directives", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  const summary = await composePost(page, {
    body: "#+TITLE: Synthetic\n\nIntro\n#+TITLE: Authored\n\nTail",
    format: "org",
    publish: false,
  });
  await followPermalink(page, summary);
  await openEditor(page);
  await page.fill(SEL.postBody, "Intro\n#+TITLE: Edited authored\n\nTail");
  await openComposerControl(page, "Format");
  await click(page, SEL.formatButton("Markdown"));
  await expect(page.locator(SEL.postBody)).toHaveValue(
    "Intro\n#+TITLE: Edited authored\n\nTail",
  );
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await followPermalink(page, page.locator(SEL.saveSummary));
  await openEditor(page);
  await expect(page.locator(SEL.postBody)).toHaveValue(
    "Intro\n#+TITLE: Edited authored\n\nTail\n",
  );
});

test("editing an AtomPub-titled Markdown Post preserves its separate title and body", async ({
  page,
  request,
}) => {
  await seedConfigViaTool("site.base_url", "https://example.com");
  const username = await signInAsNewUser(page);
  const token = await mintAppPassword(page, "Separate Markdown title");
  const created = await request.post(`${BASE_URL}/atompub/${username}/posts`, {
    headers: {
      authorization: `Basic ${Buffer.from(`${username}:${token}`).toString("base64")}`,
      "content-type": "application/atom+xml",
    },
    data: '<entry xmlns="http://www.w3.org/2005/Atom" xmlns:app="http://www.w3.org/2007/app"><title>Separate Markdown title</title><content type="text/markdown">Original plain body</content><app:control><app:draft>yes</app:draft></app:control></entry>',
  });
  expect(created.status()).toBe(201);

  await openPostFromDrafts(page, "Separate Markdown title");
  await expect(page.locator(SEL.postBody)).toHaveValue("Original plain body\n");
  await page.fill(SEL.postBody, "Edited plain body");
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await followPermalink(page, page.locator(SEL.saveSummary));
  await expect(page.locator("article .j-post-title")).toHaveText(
    "Separate Markdown title",
  );
  await openEditor(page);
  await expect(page.locator(SEL.postBody)).toHaveValue("Edited plain body\n");
  await page.fill(SEL.postBody, "# Web form title\n\nEdited plain body");
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await followPermalink(page, page.locator(SEL.saveSummary));
  await expect(page.locator("article .j-post-title")).toHaveText(
    "Web form title",
  );
  await openEditor(page);
  await page.fill(
    SEL.postBody,
    "# Revised web form title\n\nEdited plain body",
  );
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await followPermalink(page, page.locator(SEL.saveSummary));
  await expect(page.locator("article .j-post-title")).toHaveText(
    "Revised web form title",
  );
});

test("editing an AtomPub-titled HTML Post preserves its separate title and body", async ({
  page,
  request,
}) => {
  await seedConfigViaTool("site.base_url", "https://example.com");
  const username = await signInAsNewUser(page);
  const token = await mintAppPassword(page, "Separate HTML title");
  const created = await request.post(`${BASE_URL}/atompub/${username}/posts`, {
    headers: {
      authorization: `Basic ${Buffer.from(`${username}:${token}`).toString("base64")}`,
      "content-type": "application/atom+xml",
    },
    data: '<entry xmlns="http://www.w3.org/2005/Atom" xmlns:app="http://www.w3.org/2007/app"><title>Separate HTML title</title><content type="html">&lt;p&gt;Original HTML body&lt;/p&gt;</content><app:control><app:draft>yes</app:draft></app:control></entry>',
  });
  expect(created.status()).toBe(201);

  await openPostFromDrafts(page, "Separate HTML title");
  await expect(page.locator(SEL.postBody)).toHaveValue(
    "<p>Original HTML body</p>",
  );
  await page.fill(SEL.postBody, "<p>Edited HTML body</p>");
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await followPermalink(page, page.locator(SEL.saveSummary));
  await expect(page.locator("article .j-post-title")).toHaveText(
    "Separate HTML title",
  );
  await openEditor(page);
  await expect(page.locator(SEL.postBody)).toHaveValue(
    "<p>Edited HTML body</p>",
  );
});

test("an ordinary titled Org edit retains structured metadata and its schedule", async ({
  registeredPage,
}) => {
  const scheduledAt = "2999-01-01T09:00";
  const title = "Scheduled Org title";
  const slug = "scheduled-org-title-metadata";
  const summary = "Structured summary survives editing";
  const page = await registeredPage("/posts/new");
  await openComposerControl(page, "Format");
  await click(page, SEL.formatButton("Org"));
  await page.fill(
    SEL.postBody,
    `#+TITLE: ${title}\n#+KEYWORDS: orgscheduled\n\nOrg content`,
  );
  await page.fill(SEL.postSummary, summary);
  await openComposerControl(page, "Slug");
  await page.fill(SEL.postSlug, slug);
  await selectComposerAudience(page, "private");
  await applyPublicationTime(page, scheduledAt);
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);
  await followPermalink(page, page.locator(SEL.saveSummary));
  await openEditor(page);

  const assertStructuredState = async () => {
    await expect(page.locator(SEL.postBody)).toHaveValue(
      `#+TITLE: ${title}\n\nOrg content\n`,
    );
    await expect(page.locator(SEL.postSummary)).toHaveValue(summary);
    await expect(
      page.locator('.j-tag-chip-label:has-text("#orgscheduled")'),
    ).toBeVisible();
    await openComposerControl(page, "Format");
    await expect(page.locator(SEL.formatButton("Org"))).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    await openComposerControl(page, "Share with");
    const audience = page.getByRole("group", { name: "Share with" });
    await expect(
      audience.getByRole("checkbox", { name: "Public" }),
    ).not.toBeChecked();
    await expect(
      audience.getByRole("checkbox", { name: "Subscribers" }),
    ).not.toBeChecked();
    await expect(
      audience.getByText("Private — only you can see this Post."),
    ).toBeVisible();
    await openComposerControl(page, "Publish");
    await page.getByRole("button", { name: "Edit publication time" }).click();
    await expect(page.locator(SEL.publishAt)).toHaveValue(scheduledAt);
    await expect(page.locator(SEL.publishButton("true"))).toHaveText("Save");
  };

  await assertStructuredState();
  await click(page, SEL.publishButton("true"));
  await page.waitForURL((url) => !url.pathname.endsWith("/edit"));
  expect(new URL(page.url()).pathname).toContain(slug);
  await openEditor(page);
  await assertStructuredState();
});

test("switching an Org editor to Markdown does not leak its reconstructed title", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  const summary = await composePost(page, {
    body: "#+TITLE: Org title\n\nIntro\n#+TITLE: Org title\n\nTail",
    format: "org",
    publish: false,
  });
  await followPermalink(page, summary);
  await openEditor(page);
  await expect(page.locator(SEL.postBody)).toHaveValue(
    "#+TITLE: Org title\n\nIntro\n#+TITLE: Org title\n\nTail\n",
  );

  await page.fill(
    SEL.postBody,
    "Example: #+TITLE: Org title\n#+TITLE: Edited Org title\n\nIntro\n#+TITLE: Org title\n\nTail\n",
  );
  await openComposerControl(page, "Format");
  await click(page, SEL.formatButton("Markdown"));
  await expect(page.locator(SEL.postBody)).toHaveValue(
    "Example: #+TITLE: Org title\nIntro\n#+TITLE: Org title\n\nTail\n",
  );
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await followPermalink(page, page.locator(SEL.saveSummary));
  await openEditor(page);
  await expect(page.locator(SEL.postBody)).toHaveValue(
    "Example: #+TITLE: Org title\nIntro\n#+TITLE: Org title\n\nTail\n",
  );
  await openComposerControl(page, "Format");
  await expect(page.locator(SEL.formatButton("Markdown"))).toHaveAttribute(
    "aria-pressed",
    "true",
  );
});

// #77: editor updates apply the same Org normalization and precedence as the
// composer. A stale sync marker is a write precondition, so it must reject
// atomically after a previously accepted editor update.
test("Org editor update preserves canonical state when a stale sync marker rejects", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  const initialSummary = await composePost(page, {
    body: "# Initial browser post\n\nInitial body",
    publish: false,
  });

  await followPermalink(page, initialSummary);
  await openEditor(page);

  const acceptedTitle = "Accepted browser Org title";
  const acceptedSummary = "Structured editor summary";
  const acceptedSlug = "structured-editor-slug";
  const unknownDirective = "#+AUTHOR: Editor compatibility";
  const acceptedBody = "Accepted editor Org body";
  await openComposerControl(page, "Format");
  await click(page, SEL.formatButton("Org"));
  await page.fill(
    SEL.postBody,
    `#+TITLE: ${acceptedTitle}
#+DESCRIPTION: Header summary must lose
#+KEYWORDS: editororg
#+PROPERTY: JAUNDER_STATUS published
#+PROPERTY: JAUNDER_SLUG ${acceptedSlug}
${unknownDirective}

${acceptedBody}`,
  );
  await page.fill(SEL.postSummary, acceptedSummary);
  await openComposerControl(page, "Slug");
  await page.fill(SEL.postSlug, acceptedSlug);

  // Structured form fields remain authoritative over mutable metadata: save
  // stays a draft and the structured summary displaces its header. The
  // non-authoritative slug bookkeeping must agree with the structured slug.
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await expect(page.locator(SEL.saveSummary)).toContainText(
    `Slug: ${acceptedSlug}`,
  );

  await followPermalink(page, page.locator(SEL.saveSummary));
  await expect(page.locator("article .j-post-title")).toHaveText(acceptedTitle);
  await expect(page.locator("article.j-post")).toContainText(acceptedSummary);

  await openEditor(page);
  await openComposerControl(page, "Slug");
  await expect(
    page.locator('.j-tag-chip-label:has-text("#editororg")'),
  ).toBeVisible();
  await expect(page.locator(SEL.postSummary)).toHaveValue(acceptedSummary);
  await expect(page.locator(SEL.postSlug)).toHaveValue(acceptedSlug);
  const canonicalBody = page.locator(SEL.postBody);
  const canonicalSource = await canonicalBody.inputValue();
  expect(canonicalSource).toContain(unknownDirective);
  expect(canonicalSource).toContain(acceptedBody);
  expect(canonicalSource).toContain(`#+TITLE: ${acceptedTitle}`);
  expect(canonicalSource).not.toContain("#+DESCRIPTION:");
  expect(canonicalSource).not.toContain("#+KEYWORDS:");
  expect(canonicalSource).not.toContain("#+PROPERTY: JAUNDER_STATUS");
  expect(canonicalSource).not.toContain("#+PROPERTY: JAUNDER_SLUG");

  const editorUrl = page.url();
  await page.fill(
    SEL.postBody,
    `#+PROPERTY: JAUNDER_SYNCED "stale"
#+TITLE: Rejected browser Org title

Rejected editor Org body`,
  );
  await click(page, SEL.publishButton("false"));
  await expect(page.locator(SEL.editSaveConflict)).toContainText(
    "changed elsewhere",
  );
  await expect(page).toHaveURL(editorUrl);

  await openPostFromDrafts(page, acceptedTitle);
  await openComposerControl(page, "Slug");
  await expect(page.locator(SEL.postSummary)).toHaveValue(acceptedSummary);
  await expect(page.locator(SEL.postSlug)).toHaveValue(acceptedSlug);
  await expect(page.locator(SEL.postBody)).toHaveValue(
    new RegExp(acceptedBody),
  );
  await expect(page.locator(SEL.postBody)).not.toHaveValue(
    /Rejected editor Org body/,
  );
});

test("metadata-only Org composer input reports validation without saving", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  const composerUrl = page.url();

  await openComposerControl(page, "Format");
  await click(page, SEL.formatButton("Org"));
  await page.fill(SEL.postBody, "#+TITLE: No content");
  await click(page, SEL.publishButton("false"));

  await expect(page.locator(SEL.error)).toHaveText(
    "Org body contains metadata but no content",
  );
  await expect(page).toHaveURL(composerUrl);
  await expect(page.locator(SEL.saveSummary)).toHaveCount(0);
});

test("composer rejects line-breaking heading and repeated Org titles without saving", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  const composerUrl = page.url();
  await page.fill(SEL.postBody, "# First\u2028Second\n\nRejected body");
  await click(page, SEL.publishButton("false"));
  await expect(page.locator(SEL.error)).toHaveText(
    "post title must be non-empty and contain no line breaks",
  );
  await expect(page).toHaveURL(composerUrl);
  await expect(page.locator(SEL.saveSummary)).toHaveCount(0);

  await openComposerControl(page, "Format");
  await click(page, SEL.formatButton("Org"));
  await page.fill(
    SEL.postBody,
    "#+TITLE: First\n#+TITLE: Second\n\nRejected new Org body",
  );
  await click(page, SEL.publishButton("false"));
  await expect(page.locator(SEL.error)).toHaveText(
    "invalid Org metadata: invalid TITLE",
  );
  await expect(page).toHaveURL(composerUrl);
  await expect(page.locator(SEL.saveSummary)).toHaveCount(0);

  await openComposerControl(page, "Format");
  await click(page, SEL.formatButton("Markdown"));
  await page.fill(SEL.postBody, "# Accepted browser title\n\nOriginal body");
  await click(page, SEL.publishButton("false"));
  await expectFlash(page, "Draft saved.");
  await followPermalink(page, page.locator(SEL.saveSummary));
  await openEditor(page);
  const editorUrl = page.url();
  await openComposerControl(page, "Format");
  await click(page, SEL.formatButton("Org"));
  await page.fill(
    SEL.postBody,
    "#+TITLE: First\n#+TITLE: Second\n\nRejected editor body",
  );
  await click(page, SEL.publishButton("false"));
  await expect(page.locator(SEL.error)).toHaveText(
    "invalid Org metadata: invalid TITLE",
  );
  await expect(page).toHaveURL(editorUrl);

  await openPostFromDrafts(page, "Accepted browser title");
  await expect(page.locator(SEL.postBody)).toHaveValue(/Original body/);
  await expect(page.locator(SEL.postBody)).not.toHaveValue(
    /Rejected editor body/,
  );
});

// #58: list_mine failure used to collapse into [], making the picker look
// successfully empty and leaving Publish enabled. Intercept the real server-fn
// request before the composer mounts so the browser exercises the Failed arm.
test("failed named-audience load shows an error and gates compose actions", async ({
  page,
}) => {
  await signInAsNewUser(page);
  await failServerFn(page, "audiences/list_mine");
  await goto(page, "/posts/new");

  await expect(page.locator("p.error")).toHaveText(
    "Could not load named audiences.",
  );
  await expect(page.getByText("No named audiences.")).toHaveCount(0);
  await page.fill(SEL.postBody, "# Audience failure\n\nMust not publish");
  await expect(page.locator(SEL.publishButton("false"))).toBeDisabled();
  await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();
});

test("failed Named-audience load cannot overwrite an existing Named-only Post", async ({
  registeredPage,
}) => {
  await seedConfigViaTool("posts.default_audience", "private");
  const page = await registeredPage("/audiences");
  await page.fill('input[name="name"]', "Confidants");
  await click(page, 'button:has-text("Create")');
  await expect(
    page.locator(".j-audience-item", { hasText: "Confidants" }),
  ).toBeVisible();

  await openComposerFromSidebar(page);
  await openComposerControl(page, "Share with");
  await page.getByRole("checkbox", { name: "Confidants" }).check();
  await page.fill(SEL.postBody, "# Named load failure\n\nKeep this audience");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);
  await followPermalink(page, page.locator(SEL.saveSummary));
  const permalinkPath = new URL(page.url()).pathname;

  const editor = await page.context().newPage();
  try {
    await failServerFn(editor, "audiences/list_mine");
    await goto(editor, permalinkPath);
    await openEditor(editor);
    await openComposerControl(editor, "Share with");
    await expect(
      editor.getByText("Could not load named audiences."),
    ).toBeVisible();
    await expect(editor.locator(SEL.publishButton("false"))).toBeDisabled();
    await expect(editor.locator(SEL.publishButton("true"))).toBeDisabled();
    await expect(editor.locator(SEL.saveSummary)).toHaveCount(0);
  } finally {
    await editor.close();
  }

  await openEditor(page);
  await openComposerControl(page, "Share with");
  await expect(
    page.getByRole("checkbox", { name: "Confidants" }),
  ).toBeChecked();
  await expect(
    page.getByRole("checkbox", { name: "Public" }),
  ).not.toBeChecked();
  await expect(
    page
      .locator(".j-composer-control-summary")
      .filter({ hasText: "Share with" }),
  ).toContainText("1 audience");
});

test("failed Default Audience load prevents creating with a placeholder selection", async ({
  page,
}) => {
  await signInAsNewUser(page);
  await failServerFn(page, "posts/get_default_audience_selection");
  await goto(page, "/posts/new");
  await expect(
    page.getByText("Could not load the Default Audience.", { exact: false }),
  ).toBeVisible();
  await page.fill(SEL.postBody, "# Default failed\n\nMust not publish");
  await expect(page.locator(SEL.publishButton("false"))).toBeDisabled();
  await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();
  await expect(page.locator(SEL.saveSummary)).toHaveCount(0);
});

test("late Default Audience load keeps the author's intervening choice", async ({
  page,
}) => {
  await signInAsNewUser(page);
  const release = await stallServerFn(
    page,
    "posts/get_default_audience_selection",
  );
  await goto(page, "/posts/new");
  await page.fill(SEL.postBody, "# Delayed default\n\nChosen Subscribers");
  await selectComposerAudience(page, "subscribers");
  await expect(page.locator(SEL.publishButton("false"))).toBeDisabled();
  release();
  await expect(page.locator(SEL.publishButton("false"))).toBeEnabled();
  await expect(page.locator("#audience-subscribers")).toBeChecked();
  await expect(page.locator("#audience-public")).not.toBeChecked();
  await expect(
    page
      .locator(".j-composer-control-summary")
      .filter({ hasText: "Share with" }),
  ).toContainText("Subscribers");
});

test("failed editor load never shows a saveable editor", async ({ page }) => {
  await signInAsNewUser(page);
  const saved = await createPostViaApi(page, {
    body: "# Editor load failure\n\nMust remain unchanged",
    publish: false,
    audience: "private",
  });
  const editor = await page.context().newPage();
  try {
    await failServerFn(editor, "posts/get_preview");
    await goto(editor, `/posts/${saved.post_id}/edit`);
    await expect(editor.locator("main p.error")).toBeVisible();
    await expect(editor.locator(SEL.postBody)).toHaveCount(0);
    await expect(editor.locator(SEL.publishButton("false"))).toHaveCount(0);
  } finally {
    await editor.close();
  }
});

/** The Post's stored body, read back through the editor's own load. */
async function storedPostBody(page: Page, postId: number): Promise<string> {
  const fetched = await page.request.post(`${BASE_URL}/api/posts/get_preview`, {
    form: { post_id: String(postId) },
  });
  expect(
    fetched.ok(),
    `get_preview failed (${fetched.status()}): ${await fetched.text()}`,
  ).toBeTruthy();
  return ((await fetched.json()) as { snapshot: { post: { body: string } } })
    .snapshot.post.body;
}

// #2316: each editor sends the content etag it loaded, so a save from a tab
// that loaded before another tab's save is refused instead of overwriting it.
test("a stale editor tab's save is refused and keeps the other tab's content", async ({
  page,
}) => {
  await signInAsNewUser(page);
  const saved = await createPostViaApi(page, {
    body: "# Two tabs\n\noriginal body",
    publish: false,
    audience: "private",
  });
  const tabB = await page.context().newPage();
  try {
    await goto(page, `/posts/${saved.post_id}/edit`);
    await goto(tabB, `/posts/${saved.post_id}/edit`);
    await expect(page.locator(SEL.postBody)).toHaveValue(/original body/);
    await expect(tabB.locator(SEL.postBody)).toHaveValue(/original body/);

    await page.fill(SEL.postBody, "# Two tabs\n\nbody from tab A");
    await click(page, SEL.publishButton("false"));
    await expect(page.locator(SEL.saveSummary)).toContainText("Draft saved.");

    await tabB.fill(SEL.postBody, "# Two tabs\n\nbody from tab B");
    await click(tabB, SEL.publishButton("false"));
    await expect(tabB.locator(SEL.editSaveConflict)).toContainText(
      "changed elsewhere",
    );
    // The author is told the text is unsaved and that reloading replaces it.
    await expect(tabB.locator(SEL.editSaveConflict)).toContainText(
      "Copy anything you want to keep before reloading",
    );
    await expect(tabB.locator(SEL.saveSummary)).toHaveCount(0);
    // The refused text stays in the editor so the author can copy it.
    await expect(tabB.locator(SEL.postBody)).toHaveValue(/body from tab B/);

    expect(await storedPostBody(page, saved.post_id)).toContain(
      "body from tab A",
    );
  } finally {
    await tabB.close();
  }
});

// #2316: a confirmed save hands back the etag of the state it wrote, so the
// same editor's next save is current rather than stale.
test("one editor saves a draft twice in succession", async ({ page }) => {
  await signInAsNewUser(page);
  const saved = await createPostViaApi(page, {
    body: "# Twice saved\n\noriginal body",
    publish: false,
    audience: "private",
  });
  await goto(page, `/posts/${saved.post_id}/edit`);
  await expect(page.locator(SEL.postBody)).toHaveValue(/original body/);

  const saveDraft = async (body: string) => {
    await page.fill(SEL.postBody, body);
    const update = page.waitForResponse((response) =>
      response.url().endsWith("/api/posts/update"),
    );
    await click(page, SEL.publishButton("false"));
    const response = await update;
    expect(
      response.ok(),
      `posts::update failed (${response.status()}): ${await response.text()}`,
    ).toBeTruthy();
    await expect(page.locator(SEL.saveSummary)).toContainText("Draft saved.");
  };
  await saveDraft("# Twice saved\n\nfirst edit");
  await saveDraft("# Twice saved\n\nsecond edit");
  await expect(page.locator(SEL.editSaveConflict)).toHaveCount(0);

  expect(await storedPostBody(page, saved.post_id)).toContain("second edit");
});

test("authenticated user can create a post with a summary", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");

  await expect(page.locator(SEL.topbarHeading)).toHaveText("New post");
  await page.fill(SEL.postBody, "# Summary Test\n\nBody text");
  await page.fill(SEL.postSummary, "This is a summary");
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);

  await expect(page.locator(SEL.saveSummary)).toContainText("Post published.");

  const permalinkLink = page.locator('[data-test="permalink-link"]');
  const permalinkHref = await permalinkLink.getAttribute("href");
  expect(permalinkHref).toBeTruthy();

  // The subject is that the summary persisted, not the permalink's cold render,
  // so follow the flash's own "View post" link in-app (#867).
  await navigateInApp(page, () => permalinkLink.click(), {
    url: permalinkHref!,
    ready: "article h1",
  });

  await expect(page.locator("article h1")).toHaveText("Summary Test");
  await expect(page.locator("article")).toContainText("This is a summary");
});

// #545: an over-long summary (> MAX_POST_SUMMARY_CHARS = 500) is rejected
// client-side by the shared PostSummary FromStr — the newtype's own message shows
// inline once touched, and the publish button is disabled (ADR-0065
// disable-until-valid, gated on summary validity alongside the slug).
test("over-long post summary shows an inline error and gates submit", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");

  await page.fill(SEL.postBody, "# Over Cap\n\nBody text");
  const summaryInput = page.locator(SEL.postSummary);
  await summaryInput.fill("a".repeat(501));
  await summaryInput.blur();

  await expect(page.locator(SEL.error)).toBeVisible();
  await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();
});

// #545: a summary set on create can be cleared on edit. Under the typed
// Option<PostSummary> wire arg an emptied summary is omitted (dispatched as None),
// persisting as cleared — verified in the browser: create with a summary, edit,
// empty the field, save, then reopen the editor and confirm it is empty.
test("clearing a post summary on edit persists as empty", async ({
  registeredPage,
}) => {
  test.slow();
  const page = await registeredPage("/posts/new");
  await page.fill(SEL.postBody, "# Clearable\n\nbody");
  await page.fill(SEL.postSummary, "A summary to remove");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  const summary = page.locator(SEL.saveSummary);
  // The canonical permalink is the only route (#24); both hops stay in-app.
  await followPermalink(page, summary);
  const postId = await openEditor(page);
  await expect(page.locator(SEL.postSummary)).toHaveValue(
    "A summary to remove",
  );
  await page.fill(SEL.postSummary, "");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  // Reopen the editor: the summary is now empty (cleared via None-omission).
  allowSecondBoot(
    page,
    "reopening the editor from cold is what proves the emptied summary was persisted as None rather than held in client state",
  );
  await goto(page, `/posts/${postId}/edit`);
  await expect(page.locator(SEL.postSummary)).toHaveValue("");
});

// #860: the full compose page's submit controls had NO body clause in their disabled
// predicate, so an empty body left "Publish" enabled and pressing it did nothing at
// all — no error, no message, no state change. The gate and the parse are now one
// call, so a control that cannot dispatch cannot be pressed.
test(
  "an empty body disables the compose page's submit controls",
  { tag: ["@visual", "@accessibility"] },
  async ({ page, tracedContext, firstNav }) => {
    await setSeededSiteAppearance(tracedContext);
    // The name is fixed because the avatar renders it.
    await signInAsVisualUser(page, "visualcomposer");
    await goto(page, "/posts/new", { timeout: firstNav });

    await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();
    await expect(page.locator(SEL.publishButton("false"))).toBeDisabled();
    await expectVisual(page, "empty-post-composer.png");
    await expectAccessible(page);

    // Whitespace-only is rejected by PostBody::from_str exactly as empty is.
    await page.fill(SEL.postBody, "   \n\t ");
    await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();

    await page.fill(SEL.postBody, "real body text");
    await expect(page.locator(SEL.publishButton("true"))).toBeEnabled();
  },
);

// #860: a rejected body is now visible, like every other rejection in these forms.
// Gated on touch, so a composer the author has not yet typed in stays quiet.
test("a blurred blank body shows the newtype's own message", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");

  // Scoped to the body field's own wrapper, not matched on message text: a text-coupled
  // selector would silently start passing against some other field's error.
  const bodyError = page.locator(".j-composer-field span.error");
  await expect(bodyError).toHaveCount(0);

  await page.locator(SEL.postBody).click();
  await page.locator(SEL.postBody).blur();

  await expect(bodyError).toHaveText(
    "post body must contain at least one non-blank line",
  );
  await expect(bodyError).toHaveCSS("display", "block");
});

// #860: the editor carried the same missing body clause — clearing the textarea left
// Save enabled and silently inert.
test("clearing the body in the editor disables save", async ({
  page,
  registeredPage,
}) => {
  test.slow();
  // Enter an existing draft directly to isolate the editor's body gate.
  const { post_id } = await createPostViaApi(page, {
    body: "# Gate Test\n\noriginal body",
    publish: false,
  });
  await registeredPage(`/posts/${post_id}/edit`);
  await expect(page.locator(SEL.publishButton("true"))).toBeEnabled();

  await page.fill(SEL.postBody, "");
  await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();

  await page.fill(SEL.postBody, "restored body");
  await expect(page.locator(SEL.publishButton("true"))).toBeEnabled();
});

test("authenticated user can save a draft through the UI", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");

  await page.fill(SEL.postBody, "*draft*");
  await openComposerControl(page, "Format");
  await click(page, '.j-seg button:has-text("Org")');
  await openComposerControl(page, "Slug");
  await page.fill(SEL.postSlug, "Draft-Slug");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  await expect(page.locator(SEL.saveSummary)).toContainText("Draft saved.");
  await expect(page.locator(SEL.saveSummary)).toContainText("Slug: draft-slug");
});

test("full composer: narrow layout stays reachable and format round-trips", async ({
  registeredPage,
}) => {
  test.slow();
  const page = await registeredPage("/posts/new");
  await page.setViewportSize({ width: 720, height: 600 });

  await expect(page.getByLabel("Body", { exact: true })).toBeVisible();
  await openComposerControl(page, "Slug");
  await expect(page.getByLabel("Slug", { exact: true })).toBeVisible();
  await openComposerControl(page, "Publish");
  const publicationTime = page.getByRole("group", {
    name: "Publish at (optional)",
  });
  await expect(
    publicationTime.getByRole("button", { name: "Set publication time…" }),
  ).toBeVisible();
  await expect(page.getByLabel("Summary", { exact: true })).toBeVisible();
  await expect(page.getByText("Tags", { exact: true })).toBeVisible();
  const tags = page.getByLabel("Tags", { exact: true });
  await expect(tags).toBeVisible();
  await expect(tags).toHaveAttribute("placeholder", "Add tag…");

  await openComposerControl(page, "Share with");
  const audience = page.getByRole("group", { name: "Share with" });
  await expect(audience).toBeVisible();
  await expect(
    audience.getByRole("checkbox", { name: "Public" }),
  ).toBeVisible();
  await expect(
    audience.getByRole("checkbox", { name: "Subscribers" }),
  ).toBeVisible();

  await openComposerControl(page, "Format");
  const format = page.getByRole("group", { name: "Format" });
  await expect(format).toBeVisible();
  await expect(
    format.getByText("Format controls how Jaunder interprets the Body.", {
      exact: true,
    }),
  ).toHaveCount(0);
  const markdownBtn = format.getByRole("button", { name: "Markdown" });
  const orgBtn = format.getByRole("button", { name: "Org" });

  // Markdown is the default (ComposeState::default, compose_state.rs:54).
  await expect(markdownBtn).toHaveAttribute("aria-pressed", "true");
  await expect(orgBtn).toHaveAttribute("aria-pressed", "false");

  // Native button keyboard activation must change the semantic selected state.
  await orgBtn.focus();
  await page.keyboard.press("Space");
  await expect(orgBtn).toHaveAttribute("aria-pressed", "true");
  await expect(markdownBtn).toHaveAttribute("aria-pressed", "false");

  const publishButton = page.locator(SEL.publishButton("true"));
  await publishButton.scrollIntoViewIfNeeded();
  await expect(publishButton).toBeInViewport();

  const summary = await composePost(page, {
    body: FORMAT_PROBE_BODY,
    publish: true,
  });

  // The saved post really is Org, not merely a selected control.
  await followPermalink(page, summary);
  await expectRenderedFormat(page, "org");
});

test("published post renders at permalink", async ({
  page,
  registeredPage,
}) => {
  test.slow();
  // Make the permalink's cold render the only document entry.
  const { permalink } = await createPostViaApi(page, {
    body: "# Permalink Story\n\n**hello permalink**",
    publish: true,
  });
  await registeredPage(permalink);

  await expect(page.locator("article h1")).toHaveText("Permalink Story");
  await expect(page.locator(".j-post-body")).toContainText("hello permalink");
});

test("authenticated user can edit a draft post", async ({ registeredPage }) => {
  test.slow();
  // Create a draft; title embedded as # heading
  const page = await registeredPage("/posts/new");
  await page.fill(SEL.postBody, "# Original Draft\n\noriginal body");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  const summary = page.locator(SEL.saveSummary);
  // The canonical permalink is the only route (#24); both hops stay in-app.
  await followPermalink(page, summary);
  await openEditor(page);

  await expect(page.locator(SEL.topbarHeading)).toHaveText("Edit Post");

  // Update the draft; keep heading to preserve the slug
  await page.fill(SEL.postBody, "# Original Draft\n\n**edited content**");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  await expect(page.locator(SEL.saveSummary)).toContainText("Draft saved.");
  await expect(page.locator(SEL.saveSummary)).toContainText(
    "Draft saved.Slug: original-draftView post",
  );
});

test("edit page: format control prefills accessibly and round-trips a change", async ({
  registeredPage,
}) => {
  test.slow();
  // A *draft*, in *Org*. Draft because the editor renders a permalink link only
  // for an unpublished post (component.rs:1307); Org because the composer's
  // default is Markdown, so only a non-default format proves the prefill fired
  // (compose_state.rs:54 vs :104).
  const page = await registeredPage("/posts/new");
  const draftSummary = await composePost(page, {
    body: FORMAT_PROBE_BODY,
    publish: false,
    format: "org",
  });

  await followPermalink(page, draftSummary);
  await openEditor(page);

  // Guard: confirm the *body* seeded too. `dispatch_update` silently no-ops on a
  // blank body (component.rs:1096-1100), so a broken body prefill would surface
  // far below as a save that never produces a summary — a full-timeout death
  // with no clue why. Failing here instead names the cause.
  //
  // Matched loosely: the stored body is canonicalized on save, which appends a
  // trailing newline (`normalize_body_whitespace`). This guard is about the body
  // arriving at all, so pinning the exact whitespace would only make it brittle.
  await expect(page.getByLabel("Body", { exact: true })).toHaveValue(
    /^\*emphasis\*\s*$/,
  );
  await openComposerControl(page, "Slug");
  await expect(page.getByLabel("Slug", { exact: true })).toBeVisible();
  await openComposerControl(page, "Publish");
  await expect(
    page.getByLabel("Publish at (optional)", { exact: true }),
  ).toBeVisible();
  await expect(page.getByLabel("Summary", { exact: true })).toBeVisible();
  await expect(page.getByText("Tags", { exact: true })).toBeVisible();
  await expect(page.getByLabel("Tags", { exact: true })).toBeVisible();
  await openComposerControl(page, "Share with");
  await expect(
    page
      .getByRole("group", { name: "Share with" })
      .getByRole("checkbox", { name: "Public" }),
  ).toBeVisible();

  await openComposerControl(page, "Format");
  const format = page.getByRole("group", { name: "Format" });
  await expect(format).toBeVisible();
  await expect(
    format.getByText("Format controls how Jaunder interprets the Body.", {
      exact: true,
    }),
  ).toHaveCount(0);
  const markdownBtn = format.getByRole("button", { name: "Markdown" });
  const orgBtn = format.getByRole("button", { name: "Org" });

  // Prefill: the stored format, not the default, is exposed programmatically.
  await expect(orgBtn).toHaveAttribute("aria-pressed", "true");
  await expect(markdownBtn).toHaveAttribute("aria-pressed", "false");

  // Switch back to Markdown and save.
  await click(page, SEL.formatButton("Markdown"));
  await expect(markdownBtn).toHaveAttribute("aria-pressed", "true");
  await expect(orgBtn).toHaveAttribute("aria-pressed", "false");

  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  // Follow the summary this save produced; never reuse the earlier permalink.
  await followPermalink(page, page.locator(SEL.saveSummary));
  await expectRenderedFormat(page, "markdown");
});

test("Post audience picker preserves union targets and Private across save and reopen", async ({
  registeredPage,
}) => {
  await seedConfigViaTool("posts.default_audience", "private");
  test.slow();
  const page = await registeredPage("/audiences");
  for (const name of ["Confidants", "Family"]) {
    await page.fill('input[name="name"]', name);
    await click(page, 'button:has-text("Create")');
    await expect(
      page.locator(".j-audience-item", { hasText: name }),
    ).toBeVisible();
  }

  await openComposerFromSidebar(page);
  await openComposerControl(page, "Share with");
  const audience = page.getByRole("group", { name: "Share with" });
  const trigger = page
    .locator(".j-composer-control-summary")
    .filter({ hasText: "Share with" });
  const publicChoice = audience.getByRole("checkbox", { name: "Public" });
  const subscribers = audience.getByRole("checkbox", { name: "Subscribers" });
  const confidants = audience.getByRole("checkbox", { name: "Confidants" });
  const family = audience.getByRole("checkbox", { name: "Family" });
  await expect(audience.getByRole("checkbox")).toHaveCount(4);
  await expect(audience.getByText("Also share with")).toHaveCount(0);
  await trigger.focus();
  await trigger.press("Enter");
  await expect(trigger).toHaveAttribute("aria-expanded", "false");
  await trigger.press("Enter");
  await expect(trigger).toHaveAttribute("aria-expanded", "true");
  await page.keyboard.press("Tab");
  await expect(publicChoice).toBeFocused();
  await expect(trigger).toContainText("Private");
  await expect(
    audience.getByText("Private — only you can see this Post."),
  ).toBeVisible();
  await publicChoice.check();
  await subscribers.check();
  await confidants.check();
  await family.check();
  await expect(trigger).toContainText("Public");
  await page.fill(SEL.postBody, "# Targeted Draft\n\nbody for targeted draft");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  // Each hop reloads the persisted target set rather than trusting picker state.
  await followPermalink(page, page.locator(SEL.saveSummary));
  await openEditor(page);
  await openComposerControl(page, "Share with");
  const edited = page.getByRole("group", { name: "Share with" });
  await expect(edited.getByRole("checkbox", { name: "Public" })).toBeChecked();
  await expect(
    edited.getByRole("checkbox", { name: "Subscribers" }),
  ).toBeChecked();
  await expect(
    edited.getByRole("checkbox", { name: "Confidants" }),
  ).toBeChecked();
  await expect(edited.getByRole("checkbox", { name: "Family" })).toBeChecked();
  await edited.getByRole("checkbox", { name: "Public" }).uncheck();
  await expect(trigger).toContainText("Subscribers");
  await edited.getByRole("checkbox", { name: "Public" }).check();
  await expect(
    edited.getByRole("checkbox", { name: "Confidants" }),
  ).toBeChecked();
  await edited.getByRole("checkbox", { name: "Public" }).uncheck();
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);
  await followPermalink(page, page.locator(SEL.saveSummary));
  await openEditor(page);
  await openComposerControl(page, "Share with");
  const narrower = page.getByRole("group", { name: "Share with" });
  await expect(
    narrower.getByRole("checkbox", { name: "Public" }),
  ).not.toBeChecked();
  await expect(
    narrower.getByRole("checkbox", { name: "Subscribers" }),
  ).toBeChecked();
  await expect(
    narrower.getByRole("checkbox", { name: "Confidants" }),
  ).toBeChecked();
  await expect(
    narrower.getByRole("checkbox", { name: "Family" }),
  ).toBeChecked();
  await narrower.getByRole("checkbox", { name: "Subscribers" }).uncheck();
  await expect(trigger).toContainText("2 audiences");
  await narrower.getByRole("checkbox", { name: "Family" }).uncheck();
  await expect(trigger).toContainText("1 audience");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);
  await followPermalink(page, page.locator(SEL.saveSummary));
  await openEditor(page);
  await openComposerControl(page, "Share with");
  await expect(
    page.getByRole("checkbox", { name: "Confidants" }),
  ).toBeChecked();
  await click(page, ".j-audience-clear");
  await expect(trigger).toContainText("Private");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);
  await followPermalink(page, page.locator(SEL.saveSummary));
  await openEditor(page);
  await openComposerControl(page, "Share with");
  const privatePicker = page.getByRole("group", { name: "Share with" });
  await expect(
    privatePicker.getByRole("checkbox", { name: "Confidants" }),
  ).not.toBeChecked();
  await expect(
    privatePicker.getByRole("checkbox", { name: "Public" }),
  ).not.toBeChecked();
  await expect(trigger).toContainText("Private");
});

test("editing an invalid or nonexistent post shows not-found", async ({
  registeredPage,
}) => {
  // Unparseable post_id ("abc") drives the #487 `None` arm: `post_id_param`
  // yields None and the fetcher short-circuits to a client-side "Post not found"
  // with no server lookup. This is the path the sentinel removal introduced, so
  // it must be guarded against regressing to a sentinel id / wasted round-trip.
  const page = await registeredPage("/posts/abc/edit");
  await expect(page.locator(SEL.error)).toContainText("Post not found");

  // A well-formed but nonexistent id takes the unchanged `Some(id)` server path
  // and must still surface the same message (parity with pre-#487 behavior).
  allowSecondBoot(
    page,
    "the cold load of a well-formed-but-nonexistent edit route is a distinct subject (the `Some(id)` server path) from the unparseable one",
  );
  await goto(page, "/posts/999999999/edit");
  await expect(page.locator(SEL.error)).toContainText("Post not found");
});

test("live editor can reschedule and atomically save edits while unpublishing", async ({
  registeredPage,
}) => {
  test.slow();
  const FUTURE_DATETIME_LOCAL = "2999-02-03T10:15";
  const page = await registeredPage("/posts/new");
  await page.fill(SEL.postBody, "# Published Article\n\noriginal content");
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);

  const summary = page.locator(SEL.saveSummary);
  await followPermalink(page, summary);
  await openEditor(page);

  // The slug is frozen for a published Post (ADR-0130): the control is not rendered
  // at all, rather than merely sitting in a collapsed disclosure.
  await expect(page.locator(SEL.postSlug)).toHaveCount(0);
  await openComposerControl(page, "Publish");
  await page.getByRole("button", { name: "Edit publication time" }).click();
  const publicationTime = page.locator(SEL.publishAt);
  await expect(publicationTime).toBeVisible();
  await expect(publicationTime).not.toHaveValue("");
  await expect(page.locator(SEL.publishButton("false"))).toHaveText(
    "Unpublish",
  );

  await publicationTime.fill(FUTURE_DATETIME_LOCAL);
  await click(page, SEL.publishButton("true"));
  await page.waitForURL((url) => !url.pathname.endsWith("/edit"));

  await openPostFromScheduled(page, "Published Article");
  await page.fill(
    SEL.postBody,
    "# Published Article\n\nedited while unpublishing",
  );
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  await expect(page.locator(SEL.saveSummary)).toContainText("Draft saved.");
  expect(new URL(page.url()).pathname).toMatch(/\/edit$/);
  await openComposerControl(page, "Slug");
  await expect(page.locator(SEL.postSlug)).toBeVisible();
  await expect(page.locator(SEL.postBody)).toHaveValue(
    /edited while unpublishing/,
  );
  await expect(page.locator(SEL.publishButton("false"))).toHaveText(
    "Save draft",
  );

  await failServerFn(page, "posts/update");
  await page.fill(SEL.postSlug, "failed-draft-save");
  await click(page, SEL.publishButton("false"));
  await expect(page.locator(SEL.error)).toBeVisible();
  await expect(page.locator(SEL.postSlug)).toBeVisible();
  await expect(page.locator(SEL.publishButton("false"))).toHaveText(
    "Save draft",
  );
});

test("draft lifecycle: create, view, edit, and publish", async ({
  page,
  tracedContext,
}, testInfo) => {
  const firstNavigationTimeoutMs = slowBrowserFirstNavigationTimeoutMs(
    testInfo,
    12_000,
  );
  await signInAsNewUser(page);

  await goto(page, "/posts/new");
  await page.fill(SEL.postBody, "# Lifecycle Draft\n\ninitial draft body");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  // The drafts listing links only the canonical permalink (#24) and carries the
  // Edit affordance — derive both from the row (AC5).
  await navigateInApp(page, () => click(page, '.j-nav a[href="/drafts"]'), {
    url: "/drafts",
    ready: '.j-topbar h1:has-text("Drafts")',
  });
  const initialDraftRow = page.locator("li", { hasText: "Lifecycle Draft" });
  await expect(initialDraftRow).toBeVisible();
  await expect(initialDraftRow.locator('a:has-text("Preview")')).toHaveCount(0);
  const permalinkHref = await initialDraftRow
    .locator('a:has-text("Permalink")')
    .getAttribute("href");
  expect(permalinkHref).toBeTruthy();
  const permalinkUrl = permalinkHref!;
  const editHref = await initialDraftRow
    .locator('a:has-text("Edit")')
    .getAttribute("href");
  expect(editHref).toBeTruthy();

  await navigateInApp(
    page,
    () => initialDraftRow.locator('a:has-text("Edit")').click(),
    { url: editHref!, ready: SEL.postBody },
  );
  await page.fill(SEL.postBody, "# Lifecycle Draft\n\nedited draft body");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  // Follow the save-summary's own "View post" link to the permalink.
  await navigateInApp(
    page,
    () =>
      page
        .locator(SEL.saveSummary)
        .locator('[data-test="permalink-link"]')
        .click(),
    { url: permalinkUrl, ready: "article.j-post" },
  );
  // The permalink is a fresh CSR mount; under worker CPU contention (#155,
  // workers=4) its render can exceed the global 5s expect timeout, so scale
  // these post-navigation assertions with the same contention factor the
  // test-level budget uses.
  const bodyRenderTimeoutMs = slowBrowserTimeoutMs(testInfo, 5_000);
  await expect(page.locator(".j-post-body")).toContainText(
    "edited draft body",
    {
      timeout: bodyRenderTimeoutMs,
    },
  );
  await expect(page.locator(".draft-banner")).toContainText(
    "Draft - visible only to you",
    { timeout: bodyRenderTimeoutMs },
  );
  // #23/#24: the draft's PostCard offers Publish, never Unpublish (AC2).
  const draftActs = await openPostActions(page);
  await expect(
    draftActs.getByRole("button", { name: "Publish" }),
  ).toBeVisible();
  await expect(
    draftActs.getByRole("button", { name: "Unpublish" }),
  ).toHaveCount(0);

  const guestContext = await tracedContext();
  const guestPage = await guestContext.newPage();
  await goto(guestPage, permalinkUrl, { timeout: firstNavigationTimeoutMs });
  await expect(guestPage.locator("body")).not.toContainText(
    "edited draft body",
  );
  await guestContext.close();

  // Publish from the post's own permalink via the draft-aware PostCard (#23/#24):
  // Publish sits behind a confirm and, on success, navigates to the canonical
  // published permalink — where the post renders without the draft banner.
  // `page` never left the permalink — only `guestPage` navigated — so no reload
  // is needed here (#867).
  // Same-day create+publish → the permalink does not move, so `use_navigate` is a
  // router no-op and the draft→published flip comes from the in-place resource
  // refetch (#592, spec AC2). A stashed sentinel proves it happens WITHOUT a full
  // document reload (a reload would wipe it — mirrors auth.spec's login/logout).
  await page.evaluate(() => {
    (window as Window & { __jaunderNoReload?: boolean }).__jaunderNoReload =
      true;
  });
  page.once("dialog", (dialog) => dialog.accept());
  await (
    await openPostActions(page)
  )
    .getByRole("button", { name: "Publish" })
    .click();
  await expect(page.locator(".j-post-body")).toContainText(
    "edited draft body",
    {
      timeout: bodyRenderTimeoutMs,
    },
  );
  await expect(page.locator(".draft-banner")).toHaveCount(0);
  const publishNoReload = await page.evaluate(
    () =>
      (window as Window & { __jaunderNoReload?: boolean }).__jaunderNoReload ===
      true,
  );
  expect(publishNoReload).toBe(true);
});

test("a confirmed draft save keeps the editor painted (#2113)", async ({
  registeredPage,
}) => {
  // The Media control shows only when uploads are enabled; it is the first rail
  // control, so its presence is what keeps the rest of the rail from moving.
  await seedConfigViaTool("media.uploads_enabled", "true");
  const page = await registeredPage("/posts/new");
  await page.fill(SEL.postBody, "# Painted Draft\n\ninitial body");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);
  await openPostFromDrafts(page, "Painted Draft");
  const media = page.locator(".j-composer-control-summary").filter({
    has: page.getByText("Media", { exact: true }),
  });
  await expect(media).toBeVisible();

  // Hold any uploads-enabled lookup the save might trigger. If the confirmed
  // save made the editor wait on it again, the whole editor would be replaced
  // by its loading fallback and the save summary would jump under the pointer.
  const release = await stallServerFn(page, "media/get_uploads_enabled");
  await page.fill(SEL.postBody, "# Painted Draft\n\nedited body");
  await click(page, SEL.publishButton("false"));
  const summary = page.locator(SEL.saveSummary);
  await expect(summary).toContainText("Draft saved.");
  await expect(page.locator(SEL.postBody)).toBeVisible();
  await expect(media).toBeVisible();
  release();

  const permalink = summary.locator(SEL.permalinkLink);
  await navigateInApp(page, () => permalink.click(), {
    url: (await permalink.getAttribute("href"))!,
    ready: "article.j-post",
  });
});

test("per-user timeline presents and operates its continuation control", async ({
  page,
  firstNav,
}, testInfo) => {
  const perf = createPerfProbe(testInfo, "user_timeline_pagination");

  const username = await signInAsNewUser(page);

  await seedPostsViaTool(
    username,
    TIMELINE_PAGE_SIZE + TIMELINE_OVERFLOW_COUNT,
    "Timeline Post",
  );

  await goto(page, `/~${username}`, { timeout: firstNav });

  await expect(page.locator("h1", { hasText: /^Posts by / })).toContainText(
    `Posts by ${username}`,
  );
  await expect(page.locator("article.j-post")).toHaveCount(TIMELINE_PAGE_SIZE);
  await expect(page.locator("article.j-post").first()).toContainText(
    `Timeline Post ${TIMELINE_PAGE_SIZE}`,
  );

  const continuation = page.locator('button[data-jaunder-part="continuation"]');
  await expect(continuation).toHaveText("Load more");
  for (const viewport of [
    { width: 1440, height: 900 },
    { width: 390, height: 844 },
  ]) {
    await page.setViewportSize(viewport);
    const alignment = await continuation.evaluate((button) => {
      const post = document.querySelector<HTMLElement>("article.j-post");
      if (!post) throw new Error("timeline has no Post");
      return {
        actual: button.getBoundingClientRect().left,
        expected:
          post.getBoundingClientRect().left +
          Number.parseFloat(getComputedStyle(post).paddingLeft),
      };
    });
    expect(alignment.actual).toBeCloseTo(alignment.expected, 0);
  }

  const resting = await continuation.evaluate((button) => {
    const style = getComputedStyle(button);
    return {
      background: style.backgroundColor,
      borderWidth: style.borderTopWidth,
      color: style.color,
      inheritedColor: getComputedStyle(button.closest(".j-root")!).color,
    };
  });
  expect(resting.background).toBe("rgba(0, 0, 0, 0)");
  expect(resting.borderWidth).toBe("0px");
  expect(resting.color).not.toBe(resting.inheritedColor);

  await continuation.hover();
  await expect
    .poll(() =>
      continuation.evaluate(
        (button) => getComputedStyle(button).textDecorationLine,
      ),
    )
    .toContain("underline");
  // Exercise actual keyboard order rather than guessing the preceding focus
  // target from a DOM selector (which can include hidden Post actions).
  await continuation.focus();
  await page.keyboard.press("Shift+Tab");
  await page.keyboard.press("Tab");
  await expect(continuation).toBeFocused();
  await expect
    .poll(() =>
      continuation.evaluate((button) => getComputedStyle(button).outlineStyle),
    )
    .toBe("solid");

  const restingBox = await continuation.boundingBox();
  expect(restingBox).not.toBeNull();
  const release = await stallServerFn(page, "timeline/list_by_user");
  await click(page, 'button:has-text("Load more")');
  await expect(continuation).toBeDisabled();
  await expect(continuation).toHaveText("Loading…");
  const loadingBox = await continuation.boundingBox();
  expect(loadingBox).not.toBeNull();
  expect(loadingBox!.width).toBeCloseTo(restingBox!.width, 0);
  expect(loadingBox!.height).toBeCloseTo(restingBox!.height, 0);

  release();
  perf.mark("load_more_clicked");
  await expect(page.locator("article.j-post")).toHaveCount(
    TIMELINE_PAGE_SIZE + TIMELINE_OVERFLOW_COUNT,
  );
  await expect(page.locator("article.j-post").last()).toContainText(
    "Timeline Post 0",
  );
  await expect(continuation).toHaveCount(0);
  perf.mark("assertions_complete");
  await perf.log({ username });
});

test("Local shows published posts for unauthenticated visitors", async ({
  page,
  tracedContext,
  firstNav,
}, testInfo) => {
  const perf = createPerfProbe(testInfo, "local_timeline");
  await seedConfigViaTool("site.title", "Jaunder");

  const u1 = await signInAsNewUser(page);
  await seedPostsViaTool(u1, LOCAL_TIMELINE_AUTHOR_COUNT, "Local Author One");

  const secondContext = await tracedContext();
  const secondPage = await secondContext.newPage();
  const u2 = await signInAsNewUser(secondPage);
  await seedPostsViaTool(u2, LOCAL_TIMELINE_AUTHOR_COUNT, "Local Author Two");

  const guestContext = await tracedContext();
  const guestPage = await guestContext.newPage();
  await goto(guestPage, "/", { timeout: firstNav });

  await expect(guestPage.locator(SEL.topbarHeading)).toHaveText("Jaunder");

  // Own-scoped: with workers>1 other tests publish into the same global local
  // timeline, so assert a full first page exists rather than an exact count.
  // This test alone seeds 2 * LOCAL_TIMELINE_AUTHOR_COUNT (52) posts, so a full
  // page is guaranteed regardless of concurrent publishers.
  await expect
    .poll(async () => guestPage.locator("article.j-post").count())
    .toBeGreaterThanOrEqual(TIMELINE_PAGE_SIZE);
  const firstPageCount = await guestPage.locator("article.j-post").count();

  // Pagination works: "Load more" grows the rendered set.
  await click(guestPage, 'button:has-text("Load more")');
  perf.mark("load_more_clicked");
  await expect
    .poll(async () => guestPage.locator("article.j-post").count())
    .toBeGreaterThan(firstPageCount);
  perf.mark("assertions_complete");
  await perf.log();

  await guestContext.close();
  await secondContext.close();
});

test("Home shows only the authenticated User's published Posts with pagination", async ({
  page,
  tracedContext,
  firstNav,
}, testInfo) => {
  const perf = createPerfProbe(testInfo, "home_published_posts");

  const me = await signInAsNewUser(page);
  await seedPostsViaTool(me, HOME_POST_SELF_COUNT, "Home Post Mine");

  const secondContext = await tracedContext();
  const secondPage = await secondContext.newPage();
  const other = await signInAsNewUser(secondPage);
  await seedPostsViaTool(other, HOME_POST_OTHER_COUNT, "Home Post Other");

  await goto(page, "/app", { timeout: firstNav });

  await expect(page.locator(SEL.topbarHeading)).toHaveText("Home");
  await expect(page.locator("body")).toContainText("Your published Posts");
  await expect(page.locator("article.j-post")).toHaveCount(TIMELINE_PAGE_SIZE);
  await expect(page.locator("article.j-post").first()).toContainText(
    `Home Post Mine ${HOME_POST_SELF_COUNT - 1}`,
  );
  await expect(page.locator("body")).not.toContainText("Home Post Other");

  await click(page, 'button:has-text("Load more")');
  perf.mark("load_more_clicked");
  await expect(page.locator("article.j-post")).toHaveCount(
    HOME_POST_SELF_COUNT,
  );
  await expect(page.locator("body")).not.toContainText("Home Post Other");
  perf.mark("assertions_complete");
  await perf.log();

  await secondContext.close();
});

test("Home collapses its pristine composer at the scroll threshold", async ({
  page,
  firstNav,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const me = await signInAsNewUser(page);
  await seedPostsViaTool(me, HOME_POST_SELF_COUNT, "Home Collapse Post");
  await goto(page, "/app", { timeout: firstNav });

  // A clamped scroll at the top changes nothing and must not wait for an event.
  await scrollHomeTo(page, -1);
  expect(await page.evaluate(() => window.scrollY)).toBe(0);

  const expand = page.getByRole("button", { name: "Expand composer" });
  const collapse = page.getByRole("button", { name: "Collapse composer" });
  await expect(collapse).toBeVisible();
  await expect(expand).toBeHidden();

  await scrollHomeTo(page, 95);
  await expect(collapse).toBeVisible();
  await scrollHomeTo(page, 96);
  await expect(expand).toBeVisible();
  await expect(expand).toBeFocused();

  await scrollHomeTo(page, 0);
  await expand.click();
  await expect(collapse).toBeFocused();
  await page.keyboard.press("PageDown");
  await expect(expand).toBeVisible();

  await expand.click();
  await expect(collapse).toBeFocused();
  await scrollHomeTo(page, (await page.evaluate(() => window.scrollY)) + 100);
  await expect(collapse).toBeVisible();

  await scrollHomeTo(page, 0);
  await page.keyboard.press("PageDown");
  await expect(expand).toBeVisible();
});

test("Home preserves editing state while its composer is compact", async ({
  page,
  firstNav,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const me = await signInAsNewUser(page);
  await seedPostsViaTool(me, HOME_POST_SELF_COUNT, "Home Editing Post");
  await goto(page, "/app", { timeout: firstNav });

  const body = page.locator(SEL.postBody);
  const expand = page.getByRole("button", { name: "Expand composer" });
  const collapse = page.getByRole("button", { name: "Collapse composer" });
  const format = page.getByRole("button", { name: /Format Markdown/ });

  await body.focus();
  await scrollHomeTo(page, 96);
  await expect(collapse).toBeVisible();

  await body.fill("A preserved draft");
  await page.locator(".j-topbar h1").click();
  await scrollHomeTo(page, 0);
  await scrollHomeTo(page, 160);
  await expect(collapse).toBeVisible();

  await body.fill("");
  await page.locator(".j-topbar h1").click();
  await scrollHomeTo(page, 24);
  await scrollHomeTo(page, 96);
  await expect(expand).toBeVisible();

  await expand.click();
  await body.fill("A preserved draft");
  await format.click();
  await collapse.click();
  await expect(expand).toBeFocused();
  await expand.click();
  await expect(collapse).toBeFocused();
  await expect(body).toHaveValue("A preserved draft");
  await expect(format).toHaveAttribute("aria-expanded", "true");

  await page.emulateMedia({ reducedMotion: "reduce" });
  await collapse.click();
  expect(
    await page
      .locator(".j-home-composer")
      .evaluate((element) => element.getAnimations({ subtree: true }).length),
  ).toBe(0);

  await expand.click();
  await body.fill("");
  await page.locator(".j-topbar h1").click();
  await page.setViewportSize({ width: 390, height: 844 });
  await scrollHomeTo(page, 24);
  await scrollHomeTo(page, 96);
  await expect(expand).toBeVisible();
  expect(
    await page
      .locator(".j-home-chrome")
      .evaluate((element) => getComputedStyle(element).position),
  ).toBe("static");
});

test("Home collapse eligibility follows non-body edits and create outcomes", async ({
  page,
  firstNav,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const me = await signInAsNewUser(page);
  await seedPostsViaTool(me, HOME_POST_SELF_COUNT, "Home Eligibility Post");
  await goto(page, "/app", { timeout: firstNav });

  const body = page.locator(SEL.postBody);
  const summary = page.locator(SEL.postSummary);
  const expand = page.getByRole("button", { name: "Expand composer" });
  const collapse = page.getByRole("button", { name: "Collapse composer" });

  await summary.fill("Unsaved summary");
  await page.locator(".j-topbar h1").click();
  await scrollHomeTo(page, 96);
  await expect(collapse).toBeVisible();

  await summary.fill("");
  await page.locator(".j-topbar h1").click();
  await scrollHomeTo(page, 24);
  await scrollHomeTo(page, 96);
  await expect(expand).toBeVisible();

  await expand.click();
  await body.fill("Successful reset");
  await click(page, SEL.publishButton("false"));
  await expect(page.locator(".j-composer p.success")).toContainText(
    "Draft saved!",
  );
  await page.locator(".j-topbar h1").click();
  await scrollHomeTo(page, 24);
  await scrollHomeTo(page, 96);
  await expect(expand).toBeVisible();

  await navigateInApp(page, () => click(page, 'a[href="/drafts"]'), {
    url: "/drafts",
    ready: '.j-topbar h1:has-text("Drafts")',
  });
  await navigateInApp(page, () => click(page, 'a[href="/app"]'), {
    url: "/app",
    ready: ".j-composer",
  });
  await failServerFn(page, "posts/create");
  await body.fill("Failed create remains dirty");
  await click(page, SEL.publishButton("false"));
  await expect(page.locator(".j-composer p.error")).toBeVisible();
  await page.locator(".j-topbar h1").click();
  await scrollHomeTo(page, 24);
  await scrollHomeTo(page, 160);
  await expect(collapse).toBeVisible();
});

test("Home uses one responsive page scroll for its composer and Posts", async ({
  page,
  firstNav,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const me = await signInAsNewUser(page);
  await seedPostsViaTool(me, HOME_POST_SELF_COUNT, "Home Scroll Post");
  await goto(page, "/app", { timeout: firstNav });

  const topbar = page.locator(".j-topbar");
  const homeComposer = page.locator(".j-home-composer");
  const composer = page.locator(".j-composer");
  const timeline = page
    .locator(".j-scroll")
    .filter({ has: page.locator('[data-jaunder-part="post-list"]') });
  const order = page.locator('[data-jaunder-part="timeline-order"]');
  await expect(page.locator("article.j-post")).toHaveCount(TIMELINE_PAGE_SIZE);
  await page.fill(
    SEL.postBody,
    "Keep the composer expanded while checking page scroll",
  );
  await page.locator(".j-topbar h1").click();

  const expectDocumentOwnsScroll = async () => {
    const overflow = await page.evaluate(() => {
      const root = document.scrollingElement!;
      const regions = [".j-composer", ".j-scroll"].map((selector) => {
        const element = document.querySelector(selector)!;
        return {
          clientHeight: element.clientHeight,
          overflowY: getComputedStyle(element).overflowY,
          scrollHeight: element.scrollHeight,
        };
      });
      return {
        documentClientHeight: root.clientHeight,
        documentScrollHeight: root.scrollHeight,
        regions,
      };
    });
    expect(overflow.documentScrollHeight).toBeGreaterThan(
      overflow.documentClientHeight + 500,
    );
    for (const region of overflow.regions) {
      expect(region.overflowY).not.toMatch(/auto|scroll/);
      expect(region.scrollHeight).toBeLessThanOrEqual(region.clientHeight + 1);
    }
  };

  // Page Down must move the one page scroll while wide Home chrome and
  // its masthead ordering action stay pinned.
  await expectDocumentOwnsScroll();
  await page.keyboard.press("PageDown");
  await expect
    .poll(() => page.evaluate(() => window.scrollY))
    .toBeGreaterThan(200);
  const pinnedTopbar = (await topbar.boundingBox())!;
  expect(pinnedTopbar.y).toBeCloseTo(0, 0);
  expect((await homeComposer.boundingBox())!.y).toBeCloseTo(
    pinnedTopbar.height,
    0,
  );
  const pinnedOrder = (await order.boundingBox())!;
  expect(pinnedOrder.y).toBeGreaterThanOrEqual(0);
  expect(pinnedOrder.y + pinnedOrder.height).toBeLessThanOrEqual(
    pinnedTopbar.height,
  );

  // An expanded field yields stickiness to the document rather than trapping tall
  // control content inside the pinned composer.
  await page.evaluate(() => window.scrollTo(0, 0));
  const formatControl = page.getByRole("button", { name: /Format Markdown/ });
  await formatControl.click();
  await expect(formatControl).toHaveAttribute("aria-expanded", "true");
  expect(
    await page
      .locator(".j-home-chrome")
      .evaluate((element) => getComputedStyle(element).position),
  ).toBe("static");
  const formatGroup = page.getByRole("group", { name: "Format" });
  await formatGroup.scrollIntoViewIfNeeded();
  expect(await composer.evaluate((element) => element.scrollTop)).toBe(0);
  const formatBox = (await formatGroup.boundingBox())!;
  expect(formatBox.y + formatBox.height).toBeLessThanOrEqual(
    await page.evaluate(() => window.innerHeight),
  );
  await formatControl.click();

  // Ordering and continuation remain in the same document-owned scroll after each
  // timeline replacement and pagination append.
  await page.evaluate(() => window.scrollTo(0, 0));
  await Promise.all([
    page.waitForURL(`${BASE_URL}/app?order=oldest`),
    click(page, '[data-jaunder-part="timeline-order"] button'),
  ]);
  await expect(page.locator("article.j-post").first()).toContainText(
    "Home Scroll Post 0",
  );
  await expectDocumentOwnsScroll();
  await click(page, 'button:has-text("Load more")');
  await expect(page.locator("article.j-post")).toHaveCount(
    HOME_POST_SELF_COUNT,
  );
  await expectDocumentOwnsScroll();

  // The stacked mobile composer joins normal page flow and never traps disclosure
  // controls inside its own scrolling region.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.evaluate(() => window.scrollTo(0, 0));
  await expectDocumentOwnsScroll();
  const mobileComposerTop = (await homeComposer.boundingBox())!.y;
  await page.keyboard.press("PageDown");
  await expect
    .poll(() => page.evaluate(() => window.scrollY))
    .toBeGreaterThan(200);
  expect((await homeComposer.boundingBox())!.y).toBeLessThan(
    mobileComposerTop - 200,
  );

  await page
    .getByRole("button", { name: /Format Markdown/ })
    .scrollIntoViewIfNeeded();
  expect(await composer.evaluate((element) => element.scrollTop)).toBe(0);
  expect(await page.evaluate(() => window.scrollY)).toBeGreaterThan(0);
});

test("authenticated user can delete a published post", async ({
  registeredPage,
}) => {
  test.slow();
  // Create a published post; title embedded as # heading (there is no title input in the UI)
  const page = await registeredPage("/posts/new");
  await page.fill(SEL.postBody, "# Post To Delete\n\nthis will be deleted");
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);

  const permalinkLink = page.locator('[data-test="permalink-link"]');
  const permalinkHref = await permalinkLink.getAttribute("href");
  expect(permalinkHref).toBeTruthy();
  const permalinkUrl = permalinkHref!;

  // Navigate to permalink page via the publish flash's own link
  await navigateInApp(page, () => permalinkLink.click(), {
    url: permalinkUrl,
    ready: "article.j-post",
  });
  await expect(page.locator("article h1")).toHaveText("Post To Delete");

  // Delete button should be visible for the author.
  const actions = await openPostActions(page);
  await expect(actions.getByRole("button", { name: "Delete" })).toBeVisible();

  page.once("dialog", (dialog) => dialog.accept());
  await click(page, '.j-post-action-popover button:has-text("Delete")');
  await waitForSelector(page, ".success");
  await expect(page.locator(".success")).toContainText("Post deleted.");

  allowSecondBoot(
    page,
    "after the delete succeeds the app offers no control back to the deleted permalink; the fresh load is what proves it now serves Post not found",
  );
  await goto(page, permalinkUrl);
  await expect(page.locator(SEL.error)).toContainText("Post not found");

  const username = permalinkUrl.match(/\/~([^/]+)\//)?.[1];
  expect(username).toBeTruthy();
  allowSecondBoot(
    page,
    "the deleted post's permalink renders a not-found page with no link to the author timeline, so the timeline exclusion must be checked from a fresh load",
  );
  await goto(page, `/~${username}`);
  await expect(page.locator("body")).not.toContainText("Post To Delete");
});

test("published Post can be deleted from its edit form", async ({
  page,
  registeredPage,
}) => {
  const body =
    "# Delete From Editor\n\nkeep these unsaved edits until confirmed";
  const { post_id } = await createPostViaApi(page, { body });
  await registeredPage(`/posts/${post_id}/edit`);

  await page.fill(SEL.postBody, `${body}\n\nunsaved`);
  const deleteButton = page.locator('[data-test="edit-delete"]');
  await expect(deleteButton).toBeVisible();

  page.once("dialog", (dialog) => dialog.dismiss());
  await deleteButton.click();
  await expect(page).toHaveURL(new RegExp(`/posts/${post_id}/edit$`));
  await expect(page.locator(SEL.postBody)).toHaveValue(`${body}\n\nunsaved`);

  await page.evaluate(() => {
    (window as Window & { __jaunderNoReload?: boolean }).__jaunderNoReload =
      true;
  });
  page.once("dialog", (dialog) => dialog.accept());
  await deleteButton.click();
  await page.waitForURL(`${BASE_URL}/app`);
  await expect(page.locator(SEL.topbarHeading)).toHaveText("Home");
  expect(
    await page.evaluate(
      () =>
        (window as Window & { __jaunderNoReload?: boolean })
          .__jaunderNoReload === true,
    ),
  ).toBe(true);
  await expect(page.getByText("Delete From Editor")).toHaveCount(0);
});

test("draft and scheduled Posts return to their management routes after editor deletion", async ({
  page,
  registeredPage,
}) => {
  const draft = await createPostViaApi(page, {
    body: "# Draft Delete From Editor",
    publish: false,
  });
  await createPostViaApi(page, {
    body: "# Scheduled Delete From Editor",
    publishAt: "2999-01-01T09:00:00Z",
  });
  await registeredPage(`/posts/${draft.post_id}/edit`);

  page.once("dialog", (dialog) => dialog.accept());
  await page.locator('[data-test="edit-delete"]').click();
  await page.waitForURL(`${BASE_URL}/drafts`);
  await expect(page.locator(SEL.topbarHeading)).toHaveText("Drafts");

  const scheduledRow = page.locator("li", {
    hasText: "Scheduled Delete From Editor",
  });
  await expect(scheduledRow).toBeVisible();
  const editLink = scheduledRow.getByRole("link", { name: "Edit" });
  const editHref = await editLink.getAttribute("href");
  expect(editHref).toBeTruthy();
  await navigateInApp(page, () => editLink.click(), {
    url: editHref!,
    ready: SEL.postBody,
  });

  page.once("dialog", (dialog) => dialog.accept());
  await page.locator('[data-test="edit-delete"]').click();
  await page.waitForURL(`${BASE_URL}/scheduled`);
  await expect(page.locator(SEL.topbarHeading)).toHaveText("Scheduled");
});

test("editor deletion blocks competing mutations while pending", async ({
  page,
  registeredPage,
}) => {
  const { post_id } = await createPostViaApi(page, {
    body: "# Pending Editor Delete",
  });
  const release = await stallServerFn(page, "posts/delete");
  let deleteRequests = 0;
  page.on("request", (request) => {
    if (new URL(request.url()).pathname === "/api/posts/delete") {
      deleteRequests += 1;
    }
  });
  await registeredPage(`/posts/${post_id}/edit`);

  const deleteButton = page.locator('[data-test="edit-delete"]');
  const saveButton = page.locator(SEL.publishButton("true"));
  page.once("dialog", (dialog) => dialog.accept());
  await deleteButton.click();
  await expect.poll(() => deleteRequests).toBe(1);
  await expect(deleteButton).toBeDisabled();
  await expect(saveButton).toBeDisabled();

  await deleteButton.evaluate((button: HTMLButtonElement) => button.click());
  await expect.poll(() => deleteRequests).toBe(1);
  release();
  await page.waitForURL(`${BASE_URL}/app`);
});

test("editor deletion preserves form state and controls after uncertain outcomes", async ({
  page,
  registeredPage,
}) => {
  const body = "# Recover Editor Delete";
  const { post_id } = await createPostViaApi(page, { body });
  await failServerFn(page, "posts/delete");
  await registeredPage(`/posts/${post_id}/edit`);

  const editedBody = `${body}\n\nunsaved`;
  const deleteButton = page.locator('[data-test="edit-delete"]');
  const saveButton = page.locator(SEL.publishButton("true"));
  await page.fill(SEL.postBody, editedBody);
  page.once("dialog", (dialog) => dialog.accept());
  await deleteButton.click();
  await expect(page.locator(".j-edit-delete .error")).toBeVisible();
  await expect(page.locator(SEL.postBody)).toHaveValue(editedBody);
  await expect(deleteButton).toBeEnabled();
  await expect(saveButton).toBeEnabled();

  await page.unroute("**/api/posts/delete");
  await page.route("**/api/posts/delete", (route) =>
    route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({ CommitIndeterminate: null }),
    }),
  );
  page.once("dialog", (dialog) => dialog.accept());
  await deleteButton.click();
  await expect(page.locator(".j-edit-delete .error")).toContainText(
    "The post may have been deleted, but its status could not be confirmed. Refresh to check.",
  );
  await expect(page).toHaveURL(new RegExp(`/posts/${post_id}/edit$`));
  await expect(page.locator(SEL.postBody)).toHaveValue(editedBody);
  await expect(deleteButton).toBeEnabled();
  await expect(saveButton).toBeEnabled();
});

test("unpublishing follows the moved draft permalink and replaces history", async ({
  registeredPage,
}) => {
  const FUTURE_DATETIME_LOCAL = "2999-01-01T09:00";
  const page = await registeredPage("/posts/new");
  await page.fill(SEL.postBody, "# Unpublish Me\n\nsoon a draft again");
  await applyPublicationTime(page, FUTURE_DATETIME_LOCAL);
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);
  const permalinkLink = page.locator('[data-test="permalink-link"]');
  const publishedPermalink = await permalinkLink.getAttribute("href");
  expect(publishedPermalink).toBeTruthy();
  expect(publishedPermalink).toContain("/2999/01/01/");
  await navigateInApp(page, () => permalinkLink.click(), {
    url: publishedPermalink!,
    ready: "article.j-post",
  });
  await expect(
    (await openPostActions(page)).getByRole("button", { name: "Unpublish" }),
  ).toBeVisible();

  // The server recomputes the canonical permalink after clearing `published_at`.
  // Keeping the author on that Post must replace the now-abandoned URL without
  // rebooting the app.
  await page.evaluate(() => {
    (window as Window & { __jaunderNoReload?: boolean }).__jaunderNoReload =
      true;
  });
  await click(page, '.j-post-action-popover button:has-text("Unpublish")');
  await page.waitForURL((url) => url.pathname !== publishedPermalink);
  expect(new URL(page.url()).pathname).toMatch(/\/unpublish-me$/);
  await expect(page.getByText("Draft - visible only to you")).toBeVisible();
  await expect(
    (await openPostActions(page)).getByRole("button", { name: "Publish" }),
  ).toBeVisible();
  expect(
    await page.evaluate(
      () =>
        (window as Window & { __jaunderNoReload?: boolean })
          .__jaunderNoReload === true,
    ),
  ).toBe(true);

  await page.goBack();
  await page.waitForURL(/\/posts\/new$/);
});

test("same-permalink unpublish refetches the Post in place", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  await page.fill(SEL.postBody, "# Same URL Unpublish\n\nsame-day lifecycle");
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);
  const permalinkLink = page.locator('[data-test="permalink-link"]');
  const permalink = await permalinkLink.getAttribute("href");
  expect(permalink).toBeTruthy();
  await navigateInApp(page, () => permalinkLink.click(), {
    url: permalink!,
    ready: "article.j-post",
  });
  await expect(
    (await openPostActions(page)).getByRole("button", { name: "Unpublish" }),
  ).toBeVisible();

  await page.evaluate(() => {
    (window as Window & { __jaunderNoReload?: boolean }).__jaunderNoReload =
      true;
  });
  await click(page, '.j-post-action-popover button:has-text("Unpublish")');
  await expect(page).toHaveURL(new RegExp(`${permalink}$`));
  await expect(page.getByText("Draft - visible only to you")).toBeVisible();
  await expect(
    (await openPostActions(page)).getByRole("button", { name: "Publish" }),
  ).toBeVisible();
  expect(
    await page.evaluate(
      () =>
        (window as Window & { __jaunderNoReload?: boolean })
          .__jaunderNoReload === true,
    ),
  ).toBe(true);
});

// #735: `/app` renders the compact InlineComposer, whose optional summary field
// uses the shared PostSummary validation gate but has its own action buttons.
test("inline composer: over-long summary shows an inline error and gates submit", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/app");
  await waitForSelector(page, ".j-composer");

  await page.fill(`.j-composer ${SEL.postBody}`, "Compact summary gate");
  const summaryInput = page.locator(`.j-composer ${SEL.postSummary}`);
  await summaryInput.fill("a".repeat(501));
  await summaryInput.blur();

  await expect(page.locator(".j-composer .error")).toBeVisible();
  await expect(
    page.locator(`.j-composer ${SEL.publishButton("false")}`),
  ).toBeDisabled();
  await expect(
    page.locator(`.j-composer ${SEL.publishButton("true")}`),
  ).toBeDisabled();
});

test("inline composer: published post appears in timeline without page reload", async ({
  registeredPage,
}, testInfo) => {
  // The /app cockpit must already show the feed with the composer.
  const page = await registeredPage("/app");
  await waitForSelector(page, ".j-composer");

  const initialCount = await page.locator("article.j-post").count();

  await page.fill('.j-composer textarea[name="body"]', "Live refresh test");
  await click(page, '.j-composer button[name="publish"][value="true"]');
  await waitForSelector(page, ".j-composer p.success");

  // The new post should appear without a page reload.
  await expect(page.locator("article.j-post")).toHaveCount(initialCount + 1, {
    timeout: slowBrowserTimeoutMs(testInfo, 8_000),
  });
});

test("inline composer: titleless Post permalink is discoverable from Home and Local", async ({
  registeredPage,
  tracedContext,
}, testInfo) => {
  const page = await registeredPage("/app");
  await waitForSelector(page, ".j-composer");

  await page.fill('.j-composer textarea[name="body"]', "Titleless inline note");
  await selectComposerAudience(page, "public");
  await click(page, '.j-composer button[name="publish"][value="true"]');
  await waitForSelector(page, ".j-composer p.success");

  const post = page.locator("article.j-post").first();
  await expect(post).toContainText("Titleless inline note");
  const permalink = post.getByRole("link", {
    name: "Permalink",
    exact: true,
  });
  await expect(permalink).toHaveText("#");
  const href = await permalink.getAttribute("href");
  expect(href).toMatch(/^\/~/);
  await navigateInApp(page, () => permalink.click(), {
    url: href!,
    ready: '.j-topbar h1:has-text("Post by ")',
  });
  await expect(page.locator("article.j-post")).toHaveCount(1);
  await expect(page.locator(".j-post-body")).toHaveText(
    "Titleless inline note",
  );

  const anonymous = await tracedContext();
  try {
    const local = await anonymous.newPage();
    await goto(local, "/", {
      timeout: slowBrowserFirstNavigationTimeoutMs(testInfo, 20_000),
    });
    const publicPost = local.locator("article.j-post").filter({
      hasText: "Titleless inline note",
    });
    const publicPermalink = publicPost.getByRole("link", {
      name: "Permalink",
      exact: true,
    });
    await expect(publicPermalink).toHaveText("#");
    await expect(publicPermalink).toHaveAttribute("href", href!);
    await navigateInApp(local, () => publicPermalink.click(), {
      url: href!,
      ready: '.j-topbar h1:has-text("Post by ")',
    });
    await expect(local.locator("article.j-post")).toHaveCount(1);
    await expect(local.locator(".j-post-body")).toHaveText(
      "Titleless inline note",
    );
  } finally {
    await anonymous.close();
  }
});

test("inline composer: markdown heading becomes article title", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/app");
  await waitForSelector(page, ".j-composer");

  await page.fill(
    '.j-composer textarea[name="body"]',
    "# Inline Article\n\nArticle body",
  );
  await click(page, '.j-composer button[name="publish"][value="true"]');
  await waitForSelector(page, ".j-composer p.success");

  const post = page.locator("article.j-post").first();
  await expect(post.locator(".j-post-title")).toContainText("Inline Article");
  await expect(post.locator(".j-post-body")).toContainText("Article body");
  // Body is stored verbatim, so the # heading renders as <h1> inside the body
  await expect(post.locator(".j-post-body h1")).toHaveCount(1);
});

test("inline composer: publish flash is a link to the post permalink", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/app");
  await waitForSelector(page, ".j-composer");

  await page.fill('.j-composer textarea[name="body"]', "Flash link test");
  await click(page, '.j-composer button[name="publish"][value="true"]');
  await waitForSelector(page, ".j-composer p.success a");

  const link = page.locator(".j-composer p.success a");
  await expect(link).toContainText("Post published!");
  const href = await link.getAttribute("href");
  expect(href).toBeTruthy();
  expect(href).toMatch(/^\/~[^/]+\//);
});

test("inline composer: scheduled flash reports the scheduled outcome", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/app");
  await waitForSelector(page, ".j-composer");

  await page.fill('.j-composer textarea[name="body"]', "Scheduled flash test");
  await applyPublicationTime(page, "2999-01-01T09:00");
  await expect(page.locator(SEL.publishButton("true"))).toHaveText("Schedule");
  await click(page, '.j-composer button[name="publish"][value="true"]');
  await waitForSelector(page, ".j-composer p.success a");

  await expect(page.locator(".j-composer p.success a")).toContainText(
    "Post scheduled!",
  );
});

test("inline composer: draft flash links to the draft's canonical permalink", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/app");
  await waitForSelector(page, ".j-composer");

  await page.fill('.j-composer textarea[name="body"]', "Draft flash link test");
  await click(page, '.j-composer button[name="publish"][value="false"]');
  await waitForSelector(page, ".j-composer p.success a");

  const link = page.locator(".j-composer p.success a");
  await expect(link).toContainText("Draft saved!");
  const href = await link.getAttribute("href");
  expect(href).toBeTruthy();
  // #24: the flash links to the canonical permalink, never a /draft/…/preview URL.
  expect(href).toMatch(/^\/~/);
  expect(href).not.toContain("/preview");
});

test("inline composer: flash clears when user starts typing", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/app");
  await waitForSelector(page, ".j-composer");

  await page.fill('.j-composer textarea[name="body"]', "Flash clear test");
  await click(page, '.j-composer button[name="publish"][value="true"]');
  await waitForSelector(page, ".j-composer p.success");

  // Typing in the textarea should dismiss the flash immediately.
  await page.type('.j-composer textarea[name="body"]', "x");
  await expect(page.locator(".j-composer p.success")).toHaveCount(0);
});

test("inline composer: format toggle is named and keyboard-operable", async ({
  registeredPage,
}) => {
  test.slow();
  const page = await registeredPage("/app");
  await waitForSelector(page, ".j-composer");

  const composer = page.locator(".j-composer");
  await expect(composer.getByLabel("Body", { exact: true })).toBeVisible();
  await expect(composer.getByLabel("Summary", { exact: true })).toBeVisible();
  await expect(composer.getByText("Tags", { exact: true })).toBeVisible();
  const tags = composer.getByLabel("Tags", { exact: true });
  await expect(tags).toBeVisible();
  await expect(tags).toHaveAttribute("placeholder", "Add tag…");

  await openComposerControl(page, "Format");
  const format = composer.getByRole("group", { name: "Format" });
  await expect(format).toBeVisible();
  await expect(
    format.getByText("Format controls how Jaunder interprets the Body.", {
      exact: true,
    }),
  ).toHaveCount(0);
  const markdownBtn = format.getByRole("button", { name: "Markdown" });
  const orgBtn = format.getByRole("button", { name: "Org" });
  await expect(markdownBtn).toHaveAttribute("aria-pressed", "true");
  await expect(orgBtn).toHaveAttribute("aria-pressed", "false");

  await page.fill(`.j-composer ${SEL.postBody}`, FORMAT_PROBE_BODY);
  await orgBtn.focus();
  await page.keyboard.press("Enter");
  await expect(orgBtn).toHaveAttribute("aria-pressed", "true");
  await expect(markdownBtn).toHaveAttribute("aria-pressed", "false");

  // The compact composer still persists the selected format.
  await click(page, `.j-composer ${SEL.publishButton("true")}`);
  const flashLink = page.locator(".j-composer p.success a");
  await flashLink.waitFor();
  const permalinkHref = (await flashLink.getAttribute("href"))!;
  expect(permalinkHref).toBeTruthy();
  await navigateInApp(page, () => flashLink.click(), {
    url: permalinkHref,
    ready: ".j-page article.j-post",
  });

  await expectRenderedFormat(page, "org");
});

test("create post with tags via UI: tags persist and appear on the post", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");

  await page.fill(SEL.postBody, "# Tagged Post\n\ncontent");

  // Add three tags via the TagInput: type and press Enter for each
  for (const tag of ["alpha", "beta", "gamma"]) {
    await page.fill(".j-tag-text", tag);
    await page.keyboard.press("Enter");
    await waitForSelector(page, `.j-tag-chip-label:has-text("#${tag}")`);
  }

  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);
  await expect(page.locator(SEL.saveSummary)).toContainText("Post published.");

  // Follow the flash's own "View post" link to the permalink and confirm all
  // three tags appear. The subject is that the tags persisted, not the cold
  // render, so this is an in-app move (#867).
  const permalinkLink = page.locator('[data-test="permalink-link"]');
  const permalink = await permalinkLink.getAttribute("href");
  expect(permalink).toBeTruthy();
  await navigateInApp(page, () => permalinkLink.click(), {
    url: permalink!,
    ready: ".j-tag-list",
  });

  const tagList = page.locator(".j-tag-list");
  await expect(tagList).toContainText("#alpha");
  await expect(tagList).toContainText("#beta");
  await expect(tagList).toContainText("#gamma");
});

test("tag chip on permalink navigates to site tag listing", async ({
  page,
  registeredPage,
}) => {
  // Create a published post with two tags via the API. `page` is the same object
  // `registeredPage` boots; the seeded session is already on its context, so the
  // API call needs no navigation and the permalink can name the entry.
  const { post_id, permalink } = await createPostViaApi(page, {
    body: "# Chip Nav Post\n\ncontent",
    tags: ["rustlang", "nix"],
  });

  // Only the fetched client PostCard has this ID; matching visible projector markup
  // is not enough because it can be replaced before the click completes.
  await registeredPage(permalink);
  const post = page.locator(`#j-post-${post_id}`);
  await expect(post).toBeVisible();

  // Click the "rustlang" chip — Leptos router handles this client-side
  await click(page, `#j-post-${post_id} .j-tag[href="/tags/rustlang"]`);

  await waitForSelector(page, '.j-topbar:has-text("#rustlang")');

  // Post should appear in the listing
  await expect(page.locator(".j-scroll")).toContainText("Chip Nav Post");
});

test("editing a post updates tag chips and tag listing pages", async ({
  page,
  registeredPage,
}) => {
  // Use tags unique to this test so cross-test pollution can't affect the
  // /tags/:tag listing checks below.
  const { permalink, post_id } = await createPostViaApi(page, {
    body: "# Tag Edit Post\n\ncontent",
    tags: ["xedita", "xeditb", "xeditc"],
  });

  // Open the edit page directly
  await registeredPage(`/posts/${post_id}/edit`);

  // Wait for pre-populated chips from posts::get_preview to appear
  await waitForSelector(page, '.j-tag-chip-label:has-text("#xeditc")');

  // Remove the "xeditc" chip
  await page
    .locator(".j-tag-chip")
    .filter({ hasText: "#xeditc" })
    .locator(".j-tag-chip-remove")
    .click();
  await expect(
    page.locator('.j-tag-chip-label:has-text("#xeditc")'),
  ).toHaveCount(0);

  // Add a new "xeditd" chip
  await page.fill(".j-tag-text", "xeditd");
  await page.keyboard.press("Enter");
  await waitForSelector(page, '.j-tag-chip-label:has-text("#xeditd")');

  // Save (post is already published, so the button reads "Save"). On success
  // EditPostPage navigates client-side to the permalink (#592) — no document
  // reload — so a stashed sentinel survives the transition (spec AC4).
  await page.evaluate(() => {
    (window as Window & { __jaunderNoReload?: boolean }).__jaunderNoReload =
      true;
  });
  await click(page, SEL.publishButton("true"));

  // Wait for something that only exists on the destination permalink page. This is
  // a client-side router navigation (same document), so `.j-tag-list` appears via a
  // DOM swap and page.evaluate() below reads the same context — no reload race.
  await waitForSelector(page, ".j-tag-list");
  const editNoReload = await page.evaluate(
    () =>
      (window as Window & { __jaunderNoReload?: boolean }).__jaunderNoReload ===
      true,
  );
  expect(editNoReload).toBe(true);

  // Now on the permalink — verify the footer reflects the updated tag set
  const tagList = page.locator(".j-tag-list");
  await expect(tagList).toContainText("#xedita");
  await expect(tagList).toContainText("#xeditb");
  await expect(tagList).toContainText("#xeditd");
  await expect(tagList).not.toContainText("#xeditc");

  // /tags/xeditd should list it. The post's own #xeditd chip is the in-app route
  // there, and it exists only while we are still on the permalink — so this check
  // must run BEFORE the /tags/xeditc one (#867).
  await navigateInApp(
    page,
    () => page.locator('.j-tag-list .j-tag[href="/tags/xeditd"]').click(),
    { url: "/tags/xeditd", ready: '.j-topbar:has-text("#xeditd")' },
  );
  await waitForSelector(page, ".j-post-body");
  await expect(page.locator(".j-post-body")).toContainText("Tag Edit Post");

  // /tags/xeditc should no longer list the post
  allowSecondBoot(
    page,
    "the removed tag's chip no longer exists on the permalink, so nothing in the app links to /tags/xeditc — the empty listing must be checked from a fresh load",
  );
  await goto(page, "/tags/xeditc");
  await waitForSelector(page, ".j-scroll");
  await expect(page.locator(".j-scroll")).toContainText(
    "No posts with this tag yet.",
  );
});

test("user tag page lists that user's tagged posts", async ({
  page,
  registeredPage,
}) => {
  const { permalink } = await createPostViaApi(page, {
    body: "# User Tag Post\n\ncontent",
    tags: ["utaga"],
  });
  const userPath = permalink.match(/^(\/~[^/]+)\//)![1];
  await registeredPage(`${userPath}/tags/utaga`);
  await waitForSelector(page, ".j-post-body");
  await expect(page.locator(".j-scroll")).toContainText("User Tag Post");
});

test("TagInput autocomplete suggests existing tags", async ({
  page,
  registeredPage,
}) => {
  // Seed the tag corpus with a known tag
  await createPostViaApi(page, { body: "seed post", tags: ["rustlang"] });

  // Open the create form and type a prefix that matches "rustlang"
  await registeredPage("/posts/new");
  await page.fill(".j-tag-text", "rust");

  // Autocomplete dropdown should appear (150 ms debounce + fetch)
  await waitForSelector(page, ".j-tag-suggest");
  await expect(page.locator(".j-tag-suggest")).toContainText("rustlang");

  // Click the suggestion to add it as a chip
  await page.locator(".j-tag-suggest-item").first().click();
  await waitForSelector(page, '.j-tag-chip-label:has-text("#rustlang")');
});

test("TagInput: Backspace on empty input removes last chip", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");

  // Add two chips
  await page.fill(".j-tag-text", "alpha");
  await page.keyboard.press("Enter");
  await waitForSelector(page, '.j-tag-chip-label:has-text("#alpha")');
  await page.fill(".j-tag-text", "beta");
  await page.keyboard.press("Enter");
  await waitForSelector(page, '.j-tag-chip-label:has-text("#beta")');

  // Input is empty; Backspace should remove the last chip ("beta")
  await page.keyboard.press("Backspace");
  await expect(page.locator('.j-tag-chip-label:has-text("#beta")')).toHaveCount(
    0,
  );
  await expect(
    page.locator('.j-tag-chip-label:has-text("#alpha")'),
  ).toHaveCount(1);
});

test("TagInput: keyboard navigation selects autocomplete item", async ({
  page,
  registeredPage,
}) => {
  // Seed a known tag
  await createPostViaApi(page, { body: "seed post", tags: ["kbdnav"] });

  await registeredPage("/posts/new");
  await page.fill(".j-tag-text", "kbd");
  await waitForSelector(page, ".j-tag-suggest");

  // ArrowDown highlights first item; Enter commits it
  await page.keyboard.press("ArrowDown");
  await expect(page.locator(".j-tag-suggest-item.is-active")).toContainText(
    "kbdnav",
  );
  await page.keyboard.press("Enter");
  await waitForSelector(page, '.j-tag-chip-label:has-text("#kbdnav")');
  // Dropdown closes after selection
  await expect(page.locator(".j-tag-suggest")).toHaveCount(0);
});

test("TagInput: Escape dismisses autocomplete without adding a chip", async ({
  page,
  registeredPage,
}) => {
  await createPostViaApi(page, { body: "seed post", tags: ["esctest"] });

  await registeredPage("/posts/new");
  await page.fill(".j-tag-text", "esc");
  await waitForSelector(page, ".j-tag-suggest");

  await page.keyboard.press("Escape");
  await expect(page.locator(".j-tag-suggest")).toHaveCount(0);
  // No chip should have been added
  await expect(page.locator(".j-tag-chip")).toHaveCount(0);
});

test("TagInput: invalid tag text shows an error", async ({
  registeredPage,
}) => {
  const page = await registeredPage("/posts/new");
  // "bad tag" has a space — rejected by TagLabel::from_str
  await page.fill(".j-tag-text", "bad tag");
  await page.keyboard.press("Enter");

  await waitForSelector(page, ".j-tag-error");
  await expect(page.locator(".j-tag-error")).toContainText(
    "tag must be non-empty",
  );
  // No chip should appear
  await expect(page.locator(".j-tag-chip")).toHaveCount(0);
});

test("drafts list paginates unpublished posts", async ({ page, firstNav }) => {
  const username = await signInAsNewUser(page);
  await seedPostsViaTool(username, 51, "Draft Pagination Post", {
    published: false,
  });

  await goto(page, "/drafts", { timeout: firstNav });

  const rows = page.locator("ul.j-draft-list > li");
  await expect(rows).toHaveCount(50);
  await expect(rows.first()).toContainText("Draft Pagination Post 50");
  await expect(page.locator("body")).not.toContainText(
    "Draft Pagination Post 0",
  );

  await click(page, '[data-test="drafts-load-more"]');

  await expect(rows).toHaveCount(51);
  await expect(rows.last()).toContainText("Draft Pagination Post 0");
  await expect(page.locator('[data-test="drafts-load-more"]')).toHaveCount(0);
});

test(
  "draft Post actions stay compact at desktop and narrow widths",
  { tag: "@visual" },
  async ({ page, tracedContext, firstNav }) => {
    await setSeededSiteAppearance(tracedContext);
    // The region screenshot shows no username, so any fresh account matches.
    const username = await signInAsNewUser(page);
    await seedPostsViaTool(username, 1, "Compact Draft Actions", {
      published: false,
    });
    await goto(page, "/drafts", { timeout: firstNav });

    const row = page.locator(".j-draft-row", {
      hasText: "Compact Draft Actions 0",
    });
    const actions = row
      .getByRole("link", { name: "Edit" })
      .or(row.getByRole("button", { name: /Publish|Delete/ }));
    await expect(actions).toHaveCount(3);

    const desktopBoxes = await actions.evaluateAll((controls) =>
      controls.map((control) => control.getBoundingClientRect().top),
    );
    expect(Math.max(...desktopBoxes) - Math.min(...desktopBoxes)).toBeLessThan(
      2,
    );
    await expectVisualRegion(page, row, "draft-row-actions-desktop.png");

    await page.setViewportSize({ width: 375, height: 800 });
    const narrowLayout = await row.evaluate((element) => {
      const rowBounds = element.getBoundingClientRect();
      const content = element.querySelector<HTMLElement>(
        ".j-draft-row-content",
      )!;
      const contentBounds = content.getBoundingClientRect();
      const actionGroupBounds = element
        .querySelector(".j-draft-actions")!
        .getBoundingClientRect();
      const actionBounds = Array.from(
        element.querySelectorAll(".j-draft-actions .j-btn"),
        (action) => action.getBoundingClientRect(),
      );
      return {
        row: { left: rowBounds.left, right: rowBounds.right },
        contentBottom: contentBounds.bottom,
        actionGroupTop: actionGroupBounds.top,
        actions: actionBounds.map(({ left, right }) => ({ left, right })),
        contentFits: content.clientWidth >= content.scrollWidth,
      };
    });
    expect(narrowLayout.contentBottom).toBeLessThanOrEqual(
      narrowLayout.actionGroupTop,
    );
    expect(narrowLayout.contentFits).toBe(true);
    for (const action of narrowLayout.actions) {
      expect(action.left).toBeGreaterThanOrEqual(narrowLayout.row.left);
      expect(action.right).toBeLessThanOrEqual(narrowLayout.row.right);
    }
    await expectVisualRegion(page, row, "draft-row-actions-narrow.png");
  },
);

test("authenticated user can delete a draft from the drafts page", async ({
  registeredPage,
}) => {
  test.slow();
  // Create a draft; title embedded as # heading (there is no title input in the UI)
  const page = await registeredPage("/posts/new");
  await page.fill(SEL.postBody, "# Draft To Delete\n\ndraft content");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  // Navigate to drafts page via the sidebar's own Drafts nav item
  await navigateInApp(page, () => click(page, '.j-nav a[href="/drafts"]'), {
    url: "/drafts",
    ready: '.j-topbar h1:has-text("Drafts")',
  });
  await expect(page.locator("body")).toContainText("Draft To Delete");

  // Delete the draft.
  page.once("dialog", (dialog) => dialog.accept());
  await click(page, '.j-draft-row button:has-text("Delete")');
  await waitForSelector(page, ".success");
  await expect(page.locator(".success")).toContainText("Draft deleted.");
  await expect(page.locator("body")).not.toContainText("Draft To Delete");
});

test.describe("new post publication time", () => {
  test.use({ timezoneId: "UTC" });

  test("author schedules a post through the creation disclosure", async ({
    registeredPage,
    tracedContext,
  }, testInfo) => {
    await seedConfigViaTool("site.base_url", "https://example.com");
    const firstNavigationTimeoutMs = slowBrowserFirstNavigationTimeoutMs(
      testInfo,
      12_000,
    );
    const title = "Creation Schedule";
    const body = "body for a scheduled creation";
    const page = await registeredPage("/posts/new");
    await page.fill(SEL.postBody, `# ${title}\n\n${body}`);

    await openComposerControl(page, "Publish");
    await page.getByRole("button", { name: "Set publication time…" }).click();
    await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();
    await expect(page.locator(SEL.publishButton("false"))).toBeDisabled();
    await page.getByRole("button", { name: "Apply" }).click();
    await expect(page.locator(SEL.error)).toContainText(
      "Enter a valid local date and time.",
    );
    await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();
    await expect(page.locator(SEL.publishButton("false"))).toBeDisabled();

    await page.locator('input[name="publish_date"]').fill("2999-01-01");
    await expect(page.locator('input[name="publish_time"]')).toHaveValue(
      "00:00",
    );
    await page.locator('input[name="publish_time"]').fill("");
    await page.getByRole("button", { name: "Apply" }).click();
    await expect(page.locator(SEL.error)).toContainText(
      "Enter a valid local date and time.",
    );
    await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();
    await expect(page.locator(SEL.publishButton("false"))).toBeDisabled();
    await page.getByRole("button", { name: "Cancel" }).click();
    await expect(
      page.getByRole("button", { name: "Set publication time…" }),
    ).toBeVisible();
    await expect(page.locator(SEL.publishButton("true"))).toBeEnabled();
    await expect(page.locator(SEL.publishButton("false"))).toBeEnabled();

    await page.getByRole("button", { name: "Set publication time…" }).click();
    await page.getByRole("button", { name: "Cancel" }).click();
    await expect(
      page.getByRole("button", { name: "Set publication time…" }),
    ).toBeVisible();

    await applyPublicationTime(page, "2999-01-01T00:00");
    await expect(page.locator(SEL.publishButton("false"))).toBeEnabled();
    await expect(page.locator(SEL.publishButton("true"))).toHaveText(
      "Schedule",
    );
    const scheduledActionWidths = await page
      .locator(".j-composer-toolbar .j-btn")
      .evaluateAll((buttons) =>
        buttons.map((button) => button.getBoundingClientRect().width),
      );
    expect(
      Math.abs(scheduledActionWidths[0]! - scheduledActionWidths[1]!),
    ).toBeLessThan(1);

    await page.getByRole("button", { name: "Edit publication time" }).click();
    await page.locator('input[name="publish_date"]').fill("2999-02-03");
    await page.getByRole("button", { name: "Cancel" }).click();
    await expect(page.locator(".j-compose-aside")).toContainText(
      "2999-01-01 00:00 local time",
    );

    await page.getByRole("button", { name: "Edit publication time" }).click();
    await page.locator('input[name="publish_date"]').fill("2999-02-03");
    await page.getByRole("button", { name: "Apply" }).click();
    await expect(page.locator(".j-compose-aside")).toContainText(
      "2999-02-03 00:00 local time",
    );
    await page.getByRole("button", { name: "Clear publication time" }).click();
    await expect(
      page.getByRole("button", { name: "Set publication time…" }),
    ).toBeVisible();
    await expect(page.locator(SEL.publishButton("false"))).toBeEnabled();
    await expect(page.locator(SEL.publishButton("true"))).toBeEnabled();

    await applyPublicationTime(page, "2999-01-01T00:00");
    await click(page, SEL.publishButton("true"));
    await waitForSelector(page, SEL.saveSummary);

    const summary = page.locator(SEL.saveSummary);
    await expect(summary).toContainText("Post scheduled.");
    const permalink = await summary
      .locator('[data-test="permalink-link"]')
      .getAttribute("href");
    expect(permalink).toBeTruthy();
    await navigateInApp(
      page,
      () => summary.locator('[data-test="permalink-link"]').click(),
      { url: permalink!, ready: "article.j-post" },
    );
    await expect(page.locator(".j-page")).toContainText(
      "Scheduled for 2999-01-01 00:00 UTC",
    );

    const authorPath = new URL(permalink!, BASE_URL).pathname.split("/")[1]!;
    const guestContext = await tracedContext({ timezoneId: "UTC" });
    try {
      const guestPostPage = await guestContext.newPage();
      await goto(guestPostPage, permalink!, {
        timeout: firstNavigationTimeoutMs,
      });
      await expect(guestPostPage.locator("body")).not.toContainText(body);

      const guestListingPage = await guestContext.newPage();
      await goto(guestListingPage, "/", { timeout: firstNavigationTimeoutMs });
      await expect(guestListingPage.locator("body")).not.toContainText(title);

      const feed = await guestListingPage.request.get(
        `${BASE_URL}/${authorPath}/feed.atom`,
      );
      expect(feed.status(), "author feed responds").toBe(200);
      expect(
        await feed.text(),
        "scheduled post is absent from author feed",
      ).not.toContain(title);
    } finally {
      await guestContext.close();
    }
  });
});

test("scheduling a post shows a Scheduled-for badge on the drafts page", async ({
  registeredPage,
}) => {
  // A fixed far-future wall-clock time keeps the post unambiguously *scheduled*
  // no matter when the suite runs, with no Date arithmetic that could drift.
  const FUTURE_DATETIME_LOCAL = "2999-01-01T09:00";

  const page = await registeredPage("/posts/new");

  await page.fill(
    SEL.postBody,
    "# Scheduled Draft\n\nbody for a scheduled post",
  );
  await applyPublicationTime(page, FUTURE_DATETIME_LOCAL);
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);

  // The scheduled post lists on /drafts (published_at in the future), marked with
  // the "Scheduled for …" badge that distinguishes it from a true draft.
  await navigateInApp(page, () => click(page, '.j-nav a[href="/drafts"]'), {
    url: "/drafts",
    ready: '.j-topbar h1:has-text("Drafts")',
  });
  const scheduledRow = page.locator("li", { hasText: "Scheduled Draft" });
  await expect(scheduledRow).toBeVisible();
  const badge = scheduledRow.locator(".j-badge-scheduled");
  await expect(badge).toBeVisible();
  await expect(badge).toContainText("Scheduled for");
  const permalinkLink = scheduledRow.locator('a:has-text("Permalink")');
  const permalinkHref = await permalinkLink.getAttribute("href");
  expect(permalinkHref).toBeTruthy();
  expect(permalinkHref).toMatch(/\/2999\/01\/01\//);
  await navigateInApp(page, () => permalinkLink.click(), {
    url: permalinkHref!,
    ready: "article.j-post",
  });
  await expect(page.locator("article.j-post")).toContainText("Scheduled Draft");
});

test("anonymous scheduled management redirects before listing rows", async ({
  page,
}) => {
  await goto(page, "/scheduled");
  await page.waitForURL(`${BASE_URL}/login?return_to=%2Fscheduled`);
  await expect(page.locator(SEL.username)).toBeVisible();
  await expect(page.locator('[data-test="scheduled-list"]')).toHaveCount(0);
});

test("scheduled management page opens editor for reschedule and pullback", async ({
  registeredPage,
}) => {
  const ORIGINAL_SCHEDULE = "2999-01-01T09:00";
  const REPLACEMENT_SCHEDULE = "2999-02-03T10:15";
  const page = await registeredPage("/posts/new");

  await page.fill(
    SEL.postBody,
    "# Scheduled Management\n\nbody for scheduled management",
  );
  await applyPublicationTime(page, ORIGINAL_SCHEDULE);
  await click(page, SEL.publishButton("true"));
  await waitForSelector(page, SEL.saveSummary);

  await navigateInApp(page, () => click(page, '.j-nav a[href="/scheduled"]'), {
    url: "/scheduled",
    ready: '[data-test="scheduled-list"]',
  });
  const row = page.locator('[data-test="scheduled-row"]', {
    hasText: "Scheduled Management",
  });
  await expect(row).toBeVisible();
  await expect(row.locator('[data-test="scheduled-go-live"]')).toContainText(
    "2999-01-01",
  );

  await openPostFromScheduled(page, "Scheduled Management");
  await openComposerControl(page, "Publish");
  await page.getByRole("button", { name: "Edit publication time" }).click();
  await page.fill(SEL.publishAt, REPLACEMENT_SCHEDULE);
  await click(page, SEL.publishButton("true"));
  await page.waitForURL((url) => !url.pathname.endsWith("/edit"));

  await navigateInApp(page, () => click(page, '.j-nav a[href="/scheduled"]'), {
    url: "/scheduled",
    ready: '[data-test="scheduled-list"]',
  });
  const rescheduled = page.locator('[data-test="scheduled-row"]', {
    hasText: "Scheduled Management",
  });
  await expect(
    rescheduled.locator('[data-test="scheduled-go-live"]'),
  ).toContainText("2999-02-03");

  await openPostFromScheduled(page, "Scheduled Management");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);
  await expect(page.locator(SEL.saveSummary)).toContainText("Draft saved.");

  await navigateInApp(page, () => click(page, '.j-nav a[href="/scheduled"]'), {
    url: "/scheduled",
    ready: '[data-test="scheduled-empty"]',
  });
  await expect(
    page.locator('[data-test="scheduled-row"]', {
      hasText: "Scheduled Management",
    }),
  ).toHaveCount(0);

  await navigateInApp(page, () => click(page, '.j-nav a[href="/drafts"]'), {
    url: "/drafts",
    ready: '.j-topbar h1:has-text("Drafts")',
  });
  const draftRow = page.locator("li", { hasText: "Scheduled Management" });
  await expect(draftRow).toBeVisible();
  await expect(draftRow.locator(".j-badge-scheduled")).toHaveCount(0);
});
test.describe("scheduled editor local time", () => {
  test.use({ timezoneId: "America/New_York" });
  test("creation converts New York wall time and retains a committed backdate", async ({
    registeredPage,
  }) => {
    const page = await registeredPage("/posts/new");
    await page.fill(SEL.postBody, "# New York Scheduled\n\nscheduled body");
    await applyPublicationTime(page, "2999-01-01T09:00");

    const createResponse = page.waitForResponse(
      (response) =>
        new URL(response.url()).pathname === "/api/posts/create" &&
        response.request().method() === "POST",
    );
    await click(page, SEL.publishButton("true"));
    const created = (await createResponse).json() as Promise<{
      Confirmed: { post: { published_at: string } };
    }>;
    await expect(page.locator(SEL.saveSummary)).toContainText(
      "Post scheduled.",
    );
    expect((await created).Confirmed.post.published_at).toBe(
      "2999-01-01T14:00:00.000000000Z",
    );

    await page.fill(SEL.postBody, "# New York Backdate\n\nbackdated body");
    await applyPublicationTime(page, "2020-01-01T09:00");
    await expect(page.locator(SEL.publishButton("true"))).toHaveText("Publish");
    await click(page, SEL.publishButton("true"));
    await expect(page.locator(SEL.saveSummary)).toContainText(
      "Post published.",
    );

    await page.fill(SEL.postBody, "# New York Gap\nngap body");
    await openComposerControl(page, "Publish");
    await page.getByRole("button", { name: "Set publication time…" }).click();
    await page.locator('input[name="publish_date"]').fill("2027-03-14");
    await page.locator('input[name="publish_time"]').fill("02:30");
    await page.getByRole("button", { name: "Apply" }).click();
    await expect(page.locator(SEL.error)).toContainText(
      "Enter a valid local date and time.",
    );
    await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();
    await expect(page.locator(SEL.publishButton("false"))).toBeDisabled();
    await expect(page.locator(SEL.saveSummary)).toContainText(
      "Post published.",
    );
  });

  test("saving an untouched repeated local time preserves its exact instant", async ({
    registeredPage,
  }) => {
    const EXACT_FOLD_INSTANT = "2999-11-03T05:30:00.123456789Z";
    const page = await registeredPage("/posts/new");
    const created = await createPostViaApi(page, {
      body: "# Exact Scheduled Post\n\nbody",
      publish: true,
      publishAt: EXACT_FOLD_INSTANT,
    });

    await openPostFromDrafts(page, "Exact Scheduled Post");
    await openComposerControl(page, "Publish");
    await page.getByRole("button", { name: "Edit publication time" }).click();
    await expect(page.locator(SEL.publishAt)).toHaveValue("2999-11-03T01:30");

    const before = await page.request.post(
      `${BASE_URL}/api/posts/get_preview`,
      {
        form: { post_id: String(created.post_id) },
      },
    );
    expect(
      before.ok(),
      `get_preview failed before untouched save (${before.status()}): ${await before.text()}`,
    ).toBeTruthy();
    const beforePreview = (await before.json()) as {
      snapshot: { post: { post: { published_at: string } } };
    };
    const original = beforePreview.snapshot.post.post.published_at;
    // PostgreSQL normalizes to microseconds while SQLite retains nanoseconds.
    // Both must retain sub-minute precision; equality below proves the editor is lossless.
    expect(original).toContain(".123456");

    await click(page, SEL.publishButton("true"));
    await page.waitForURL((url) => !url.pathname.endsWith("/edit"));

    const after = await page.request.post(`${BASE_URL}/api/posts/get_preview`, {
      form: { post_id: String(created.post_id) },
    });
    expect(
      after.ok(),
      `get_preview failed after untouched save (${after.status()}): ${await after.text()}`,
    ).toBeTruthy();
    const afterPreview = (await after.json()) as {
      snapshot: { post: { post: { published_at: string } } };
    };
    expect(afterPreview.snapshot.post.post.published_at).toBe(original);
  });

  test("an author can reschedule, unpublish, draft, and reschedule a Post", async ({
    registeredPage,
  }) => {
    const ORIGINAL_SCHEDULE = "2999-01-01T09:00";
    const REPLACEMENT_SCHEDULE = "2999-02-03T10:15";
    const FINAL_SCHEDULE = "2999-04-05T11:30";
    const page = await registeredPage("/posts/new");

    await page.fill(
      SEL.postBody,
      "# Scheduled Draft\n\nbody for scheduled editor management",
    );
    await applyPublicationTime(page, ORIGINAL_SCHEDULE);
    await click(page, SEL.publishButton("true"));
    await waitForSelector(page, SEL.saveSummary);

    await openPostFromDrafts(page, "Scheduled Draft");
    await openComposerControl(page, "Publish");
    await page.getByRole("button", { name: "Edit publication time" }).click();
    await expect(page.locator(SEL.publishAt)).toHaveValue(ORIGINAL_SCHEDULE);
    await expect(page.locator(SEL.publishButton("true"))).toHaveText("Save");
    await expect(page.locator(SEL.publishButton("false"))).toHaveText(
      "Unpublish",
    );
    await expect(page.locator(SEL.postSlug)).toHaveCount(0);

    await page.fill(SEL.publishAt, REPLACEMENT_SCHEDULE);
    await click(page, SEL.publishButton("true"));
    await page.waitForURL((url) => !url.pathname.endsWith("/edit"));

    await openPostFromDrafts(page, "Scheduled Draft");
    await openComposerControl(page, "Publish");
    await page.getByRole("button", { name: "Edit publication time" }).click();
    await expect(page.locator(SEL.publishAt)).toHaveValue(REPLACEMENT_SCHEDULE);

    await page.fill(SEL.publishAt, "2027-03-14T02:30");
    await expect(page.locator(SEL.error)).toContainText(
      "Enter a valid local date and time",
    );
    await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();
    await expect(page.locator(SEL.publishButton("false"))).toBeEnabled();
    expect(new URL(page.url()).pathname).toMatch(/\/edit$/);

    await openPostFromDrafts(page, "Scheduled Draft");
    await openComposerControl(page, "Publish");
    await page.getByRole("button", { name: "Edit publication time" }).click();
    await expect(page.locator(SEL.publishAt)).toHaveValue(REPLACEMENT_SCHEDULE);
    await page.fill(SEL.publishAt, "");
    await expect(page.locator(SEL.publishButton("true"))).toBeDisabled();
    await expect(page.locator(SEL.publishButton("false"))).toBeEnabled();
    expect(new URL(page.url()).pathname).toMatch(/\/edit$/);

    await openPostFromDrafts(page, "Scheduled Draft");
    await openComposerControl(page, "Publish");
    await page.getByRole("button", { name: "Edit publication time" }).click();
    await expect(page.locator(SEL.publishAt)).toHaveValue(REPLACEMENT_SCHEDULE);
    await click(page, SEL.publishButton("false"));
    await waitForSelector(page, SEL.saveSummary);
    const pullbackSummary = page.locator(SEL.saveSummary);
    await expect(pullbackSummary).toContainText("Draft saved.");
    await expect(
      pullbackSummary.locator('[data-test="slug-value"]'),
    ).toHaveAttribute("data-slug", "scheduled-draft");
    await expect(pullbackSummary.locator(SEL.permalinkLink)).toHaveAttribute(
      "href",
      /\/scheduled-draft$/,
    );
    expect(new URL(page.url()).pathname).toMatch(/\/edit$/);

    await openComposerControl(page, "Slug");
    await expect(page.locator(SEL.postSlug)).toBeVisible();
    await page.fill(SEL.postSlug, "scheduled-draft-reopened");
    await click(page, SEL.publishButton("false"));
    await waitForSelector(page, SEL.saveSummary);
    await expect(
      page.locator(SEL.saveSummary).locator('[data-test="slug-value"]'),
    ).toHaveAttribute("data-slug", "scheduled-draft-reopened");
    const draftPermalink = await followPermalink(
      page,
      page.locator(SEL.saveSummary),
    );
    expect(draftPermalink).toContain("/scheduled-draft-reopened");
    expect(page.url()).toContain("/scheduled-draft-reopened");

    await openEditor(page);
    await openComposerControl(page, "Publish");
    await page.getByRole("button", { name: "Set publication time…" }).click();
    await page.locator('input[name="publish_date"]').fill("2999-04-05");
    await page.locator('input[name="publish_time"]').fill("11:30");
    await page.getByRole("button", { name: "Apply" }).click();
    await click(page, SEL.publishButton("true"));
    await page.waitForURL((url) => !url.pathname.endsWith("/edit"));

    await openPostFromDrafts(page, "Scheduled Draft");
    await openComposerControl(page, "Publish");
    await page.getByRole("button", { name: "Edit publication time" }).click();
    await expect(page.locator(SEL.publishAt)).toHaveValue(FINAL_SCHEDULE);
    await expect(page.locator(SEL.postSlug)).toHaveCount(0);
  });
});

test("scheduling from the edit page shows a Scheduled-for badge on the drafts page", async ({
  registeredPage,
}) => {
  // The editor renders the same accessible schedule control the composer does
  // (`ComposeOptions`, #863).
  // Mirrors the composer-side test above, with one deliberate
  // difference in the settle step: a *scheduled* publish sets `published_at` to a
  // future instant, so `EditSaveOutcome` takes its `Ok(_)` "Redirecting…" arm rather
  // than rendering the `.j-save-summary` block the draft-save path renders.

  // Create a draft and reach its edit page through the shared in-app hops.
  const page = await registeredPage("/posts/new");
  await page.fill(SEL.postBody, "# Scheduled From Editor\n\nbody");
  await click(page, SEL.publishButton("false"));
  await waitForSelector(page, SEL.saveSummary);

  await followPermalink(page, page.locator(SEL.saveSummary));
  await openEditor(page);
  await expect(page.locator(SEL.topbarHeading)).toHaveText("Edit Post");

  // The post is still a draft, so the slug and schedule controls are rendered.
  await openComposerControl(page, "Slug");
  await expect(page.getByLabel("Slug", { exact: true })).toBeVisible();
  await openComposerControl(page, "Publish");
  await page.getByRole("button", { name: "Set publication time…" }).click();
  await page.locator('input[name="publish_date"]').fill("2999-01-01");
  await page.locator('input[name="publish_time"]').fill("09:00");
  await page.getByRole("button", { name: "Apply" }).click();
  await expect(page.locator(SEL.publishButton("false"))).toBeEnabled();
  await expect(page.locator(SEL.publishButton("true"))).toHaveText("Schedule");
  await page.getByRole("button", { name: "Clear publication time" }).click();
  await expect(page.locator(SEL.publishButton("true"))).toHaveText("Publish");
  await applyPublicationTime(page, "2999-01-01T09:00");
  await expect(page.locator(SEL.publishButton("true"))).toHaveText("Schedule");
  await click(page, SEL.publishButton("true"));

  // Settle before navigating, or the `goto` races the in-flight update. The signal is
  // the editor's own redirect: `publish_redirect` (page_state.rs:127) returns the
  // permalink whenever the settled post has a `published_at`, and a future schedule
  // makes that `Some`, so a scheduled publish always leaves `/edit`.
  await page.waitForURL((url) => !url.pathname.endsWith("/edit"));

  await navigateInApp(page, () => click(page, '.j-nav a[href="/drafts"]'), {
    url: "/drafts",
    ready: '.j-topbar h1:has-text("Drafts")',
  });
  const editorScheduledRow = page.locator("li", {
    hasText: "Scheduled From Editor",
  });
  await expect(editorScheduledRow).toBeVisible();
  const editorBadge = editorScheduledRow.locator(".j-badge-scheduled");
  await expect(editorBadge).toBeVisible();
  await expect(editorBadge).toContainText("Scheduled for");
});

// #671: `/` is the one timeline whose Loading arm is reachable ONLY by a client-side
// nav — a full load of it is always projector-seeded (`site_timeline` has no shell
// fallback, unlike the profile/tag routes), so it never paints Loading. An unseeded
// arrival must paint `.j-loading` until the aggregate page-and-identity destination
// resolves — not flash `TimelineRows`' empty state or a made-up default identity.
test("unseeded client-nav to / defers the masthead until identity resolves", async ({
  page,
}) => {
  // Enter on a NON-`/` URL. Home reads its projector seed from the INITIAL document
  // and that context persists for the SPA's life, so a document entered on `/` stays
  // seeded and never reaches the Loading arm. `/forgot-password` is the SPA shell:
  // no seed, and not a D6 holdout URL.
  await goto(page, "/forgot-password");

  // A full document load would wipe this; a client-side nav preserves it — the same
  // probe auth.spec.ts uses to prove its login/logout navs are client-side.
  await page.evaluate(() => {
    (window as Window & { __jaunderNoReload?: boolean }).__jaunderNoReload =
      true;
  });

  // Register the stall BEFORE the click, or the fetch escapes the route.
  const release = await stallServerFn(page, "timeline/list_local_timeline");
  await click(page, ".j-brand");

  // Loading arm: identity and timeline are one coherent destination, so an
  // unseeded route paints neither a stale/default masthead nor timeline rows.
  await waitForSelector(page, ".j-loading");
  await expect(page.locator(".j-loading")).toBeVisible();
  await expect(page.locator(".j-topbar")).toHaveCount(0);
  await expect(page.locator(".j-scroll")).toHaveCount(0);

  // The nav really was client-side — otherwise the Loading arm above is a full-load
  // artifact and this test proves nothing about the gate.
  const sameDocument = await page.evaluate(
    () =>
      (window as Window & { __jaunderNoReload?: boolean }).__jaunderNoReload ===
      true,
  );
  expect(sameDocument).toBe(true);

  release();

  // The resolved aggregate commits identity and rows together.
  await waitForSelector(page, ".j-scroll");
  await expect(page.locator(".j-topbar")).toBeVisible();
  await expect(page.locator(SEL.topbarHeading)).toHaveText("Jaunder");
  await expect(page.locator(".j-loading")).toHaveCount(0);

  // ...and still precedes the rows. Playwright locators do not express document
  // order, so ask the DOM directly.
  const mastheadFirst = await page.evaluate(() => {
    const masthead = document.querySelector(".j-topbar");
    const scroll = document.querySelector(".j-scroll");
    if (!masthead || !scroll) return false;
    // DOCUMENT_POSITION_FOLLOWING === 4
    return (masthead.compareDocumentPosition(scroll) & 4) !== 0;
  });
  expect(mastheadFirst).toBe(true);
});
