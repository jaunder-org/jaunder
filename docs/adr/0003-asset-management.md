# ADR-0003: Asset Management for Single-Binary Distribution

- Status: accepted
- Deciders: mdorman, Gemini CLI
- Date: 2026-05-14

## Context and Problem Statement

To fulfill the goal of being a "single-binary" application, Jaunder needs a way
to serve static assets (CSS, JS, themes) without requiring external files to be
present on the target filesystem.

## Decision Drivers

- Ease of Deployment: A single file is easier to distribute and run.
- Performance: Fast access to assets and support for browser caching.
- Theming: Support for multiple themes and user-uploadable stylesheets.

## Decision Outcome

Chosen option: Use `rust-embed` to embed CSS and other static assets directly
into the server binary.

### Implementation Details

- `jaunder.css` and `jaunder-themes.css` are embedded using `rust-embed`.
- Dedicated Axum handlers serve these files from the binary, including ETag and
  conditional-request support (via `axum-embed`).

  > **Annotation (2026-11-29).** As of #2202, the `axum-embed` detail had been
  > retired. #1695 ([ADR-0235](0235-unified-theme-and-application-assets.md))
  > had replaced these handlers with shared digest-addressed delivery, which
  > kept ETag and conditional-request support, and #2202 removed the then-unused
  > dependency. The embedding decision remained unchanged. Current behavior:
  > [ARCHITECTURE.md](../ARCHITECTURE.md#shared-styling-asset-lifecycle).

- Theme switching is handled via a `data-theme` attribute on the HTML shell.
- User-uploadable stylesheets remain architecturally distinct and are served
  from the storage layer.

> **Annotation (2026-08-12).** User-uploadable stylesheets (also named as a
> decision driver above) were an anticipated feature and were never built: there
> is no CSS handling in `storage/`, no config key, and no route in `server/src`.
> The embedding decision itself — `rust-embed` for the built-in CSS — is live
> and unchanged. Current inventory: [ARCHITECTURE.md](../ARCHITECTURE.md).

## Consequences

- Good: No external asset files needed for deployment.
- Good: Clean separation between base styles and user customizations.
- Bad: Assets are coupled to the Rust build cycle (though `rust-embed` supports
  disk-reads in debug mode).

> **Annotation (2026-11-22).** Debug builds now embed too
> (`rust-embed/debug-embed`, #2048), so the debug disk-read mitigation above is
> retired. Run-time reads used an absolute path the compile cache could not key
> on. See [ARCHITECTURE.md](../ARCHITECTURE.md).
