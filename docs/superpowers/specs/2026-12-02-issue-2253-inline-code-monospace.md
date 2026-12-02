# Issue #2253 — inline code renders in the body font

## Outcome

Inline code in a Post body — Org `~code~` and `=verbatim=`, Markdown
`` `code` `` — renders in the theme's monospace font (`--font-mono`) wherever
Post bodies are shown: the app timeline, the permalink, and the public pages.

## Diagnosis

This is a styling bug, not an orgize bug. orgize already emits `<code>` for both
`~x~` and `=x=`, and the sanitizer keeps `<code>`. But
`server/assets/jaunder.css` sets `.j-root * { font-family: var(--font-body) }`,
which overrides the browser's default monospace for `<code>`. Only
`.j-post-body pre *` puts `--font-mono` back, so code blocks are monospace and
inline code is not.

## Approach and tradeoffs

Add `.j-post-body code` to the existing rule that sets
`font-family: var(--font-mono)` for `.j-post-body pre, .j-post-body pre *`. Its
specificity (0,1,1) beats `.j-root *` (0,1,0). System themes already define
`--font-mono`, and custom themes that set it get it here too.

Only the font changes. Inline code gets no background, padding or size change:
the issue asks only for monospace, and those choices belong to a later design
pass. The fix is scoped to Post bodies. Other `<code>` in app chrome (for
example `.j-backup-note code`) keeps its current styling.

## Acceptance

- Extend the existing e2e test "published Org source blocks are distinct and
  readable on narrow screens" (`end2end/tests/posts.spec.ts`). Its Org body gets
  a paragraph with `~inline~` code. The test asserts that the computed
  `font-family` of `.j-post-body p code` equals that of the Post's `<pre>`, and
  differs from that of the surrounding `<p>`. Check this on the signed-in
  permalink, `/app` and the anonymous public permalink, all of which the test
  already visits. Before the fix this assertion fails; after it, it passes
  (`dev e2e-local`). Markdown backticks are not tested separately because the
  selector doesn't depend on the source format: both formats emit `<code>`.
- `visual-proof`: before and after screenshots of the permalink for that Post on
  the default theme at desktop width, showing the inline code.

## Boundaries

- No orgize, sanitizer or render-pipeline changes.
- No new inline-code decoration (background, padding, border, size).
- No changes to code-block styling or syntax highlighting.
