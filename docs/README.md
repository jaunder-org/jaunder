# Documentation Index

Entry point and map for Jaunder's documentation. New here? Start with the
[root README](../README.md), then [CONTRIBUTING](../CONTRIBUTING.md) — the
definitive working hub for humans and agents.

## Durable docs

| Doc                                                           | What it's for                                                                         |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| [CONTRIBUTING](../CONTRIBUTING.md)                            | Definitive working guide: setup, hooks, workflow, testing, invariants. Read first.    |
| [CONTEXT](../CONTEXT.md)                                      | Domain glossary / ubiquitous language for Jaunder.                                    |
| [ARCHITECTURE](ARCHITECTURE.md)                               | System architecture (Leptos, single-binary, storage); links the ADRs.                 |
| [DESIGN](DESIGN.md)                                           | High-level design / how an instance runs.                                             |
| [deployment](deployment.md)                                   | Operator guide: deploy, secrets, upgrade, backup, recovery, and limits.               |
| [TESTING](TESTING.md)                                         | How the testing layers fit together: what each runs and costs, who owns each verdict. |
| [codebase-audits](codebase-audits.md)                         | Method for finding and remediating accumulated design and maintenance cruft.          |
| [ROADMAP](ROADMAP.md)                                         | Where the delivery plan lives, and the retired roadmap.                               |
| [invocation-traces](invocation-traces.md)                     | Capture and inspect local `test-local` Perfetto traces.                               |
| [observability](observability.md)                             | OpenTelemetry tracing for backend + e2e.                                              |
| [web-style-guide](web-style-guide.md)                         | Conventions for the `web/` Leptos components and widgets.                             |
| [themes](themes.md)                                           | Create, test, modify, publish, and deploy custom public themes.                       |
| [atompub-marsedit-acceptance](atompub-marsedit-acceptance.md) | Manual MarsEdit/AtomPub (RFC 5023) acceptance checklist.                              |

## Architecture Decision Records

Architecture decisions live in [`adr/`](adr/), one file per decision (see
[ADR-0000: Documentation Strategy](adr/0000-documentation-strategy.md) for the
convention). See the Status column below for each ADR's current status.

<!-- adr-table:begin -->

| #                                                                        | Title                                                                                                        | Status     |
| ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------ | ---------- |
| [0000](adr/0000-documentation-strategy.md)                               | Documentation Strategy                                                                                       | accepted   |
| [0001](adr/0001-storage-backends.md)                                     | Pluggable Storage Backends                                                                                   | accepted   |
| [0002](adr/0002-frontend-framework.md)                                   | Frontend Framework Selection                                                                                 | accepted   |
| [0003](adr/0003-asset-management.md)                                     | Asset Management for Single-Binary Distribution                                                              | accepted   |
| [0004](adr/0004-pagination-strategy.md)                                  | Pagination Strategy                                                                                          | accepted   |
| [0005](adr/0005-unified-content-model.md)                                | Unified Content Model                                                                                        | accepted   |
| [0006](adr/0006-storage-isolation.md)                                    | Storage Isolation (Shared Ingestion vs. Private Copies)                                                      | accepted   |
| [0007](adr/0007-auth-mechanisms.md)                                      | Dual-Path Authentication Mechanisms                                                                          | accepted   |
| [0008](adr/0008-deployment-model.md)                                     | Single-Binary Deployment Model                                                                               | accepted   |
| [0009](adr/0009-edit-delete-policy.md)                                   | High-Fidelity Retention Policy                                                                               | accepted   |
| [0010](adr/0010-protocol-integration.md)                                 | Multi-Protocol Integration Strategy                                                                          | accepted   |
| [0011](adr/0011-unified-observability.md)                                | Unified Observability Strategy                                                                               | accepted   |
| [0012](adr/0012-environment-aware-timeouts.md)                           | Environment-Aware E2E Timeouts                                                                               | accepted   |
| [0013](adr/0013-server-submodule-pattern.md)                             | Server Submodule Pattern for Web-Layer Modules                                                               | superseded |
| [0014](adr/0014-atompub-authentication.md)                               | AtomPub Authentication via App-Specific Passwords                                                            | accepted   |
| [0015](adr/0015-atompub-serialization-surfaces.md)                       | Separate Serialization Surfaces for Syndication and AtomPub                                                  | accepted   |
| [0016](adr/0016-dependency-injection-and-appstate.md)                    | Dependency Injection, the `AppState` Bundle, and the Composition Root                                        | accepted   |
| [0017](adr/0017-error-handling-and-the-public-boundary.md)               | Error Handling — Typed Domain Errors, a Masked Public Boundary, and Typed Internal Sources                   | accepted   |
| [0018](adr/0018-constant-time-authentication.md)                         | Timing-Equalized Authentication (Username-Enumeration Resistance)                                            | accepted   |
| [0019](adr/0019-generic-storage-backend-via-dialect.md)                  | Generic storage backends via a `Backend` marker and per-trait `Dialect`                                      | accepted   |
| [0020](adr/0020-content-visibility-and-subscription-model.md)            | Content Visibility and Subscription Model                                                                    | accepted   |
| [0021](adr/0021-sqlite-transaction-discipline.md)                        | SQLite Dialect Transaction Discipline                                                                        | accepted   |
| [0022](adr/0022-validate-before-expensive-work.md)                       | Validate Cheaply Before Expensive Work for High-Entropy Secrets                                              | accepted   |
| [0023](adr/0023-atompub-jaunder-wire-extensions.md)                      | AtomPub Jaunder Wire Extensions                                                                              | accepted   |
| [0024](adr/0024-server-side-org-canonicalization.md)                     | Server-Side Org Canonicalization and the Local-vs-Served Representation Principle                            | accepted   |
| [0025](adr/0025-unicode-slug-generation.md)                              | Unicode-Preserving, Never-Fail Slug Generation                                                               | accepted   |
| [0026](adr/0026-test-fault-injection-hooks-feature.md)                   | Test-Only Fault-Injection Hooks Behind a `test-utils` Feature                                                | accepted   |
| [0027](adr/0027-scheduled-publishing-time-gated-visibility.md)           | Scheduled Publishing — Time-Gated Visibility and Restart-Durable Go-Live                                     | accepted   |
| [0028](adr/0028-devtool-vs-xtask-boundary.md)                            | The `devtool` / `xtask` Boundary — In-Sandbox Producer vs. Host Analyzer                                     | accepted   |
| [0029](adr/0029-git-enforced-verify-gate.md)                             | Git-Enforced Verify Gate — Hook-Routed check/validate and Clean-Tree Gating                                  | accepted   |
| [0030](adr/0030-coverage-reanchor-text-identity.md)                      | Coverage Re-Anchor by Text Identity                                                                          | superseded |
| [0031](adr/0031-elisp-separately-tested-subproject.md)                   | Elisp as a Separately-Tested Subproject                                                                      | accepted   |
| [0032](adr/0032-e2e-zero-panic-gate.md)                                  | E2E Zero-Panic Gate and Visible-by-Default Server Log                                                        | accepted   |
| [0033](adr/0033-shared-db-test-harness-crate.md)                         | In-`storage` `test_support` Module for Both-Backend Test Parametrization                                     | accepted   |
| [0034](adr/0034-ci-e2e-matrix-distribution.md)                           | CI E2E {backend}×{browser} Matrix Distribution                                                               | accepted   |
| [0035](adr/0035-elisp-live-integration-harness.md)                       | Live Integration Testing of the Emacs Client via a Self-Booting Harness                                      | accepted   |
| [0036](adr/0036-identifier-collision-policy.md)                          | Identifier-Collision Policy for ADRs and Migrations                                                          | accepted   |
| [0037](adr/0037-e2e-failure-diagnostics-capture.md)                      | e2e VM Diagnostics Captured Before Failure and Recovered from the Kept outPath                               | accepted   |
| [0038](adr/0038-emacs-http-transport-plz-not-url-el.md)                  | The Emacs AtomPub Transport Uses `plz` (curl), Not `url.el`                                                  | accepted   |
| [0039](adr/0039-e2e-parallelism-via-per-test-identity-fixtures.md)       | Per-test identity fixtures for parallel-safe e2e specs (parallelism deferred to #173)                        | accepted   |
| [0040](adr/0040-web-rendering-leptos-csr.md)                             | Web rendering: leptos-CSR (drop concurrent reactive SSR)                                                     | accepted   |
| [0041](adr/0041-public-projector-and-csr-client.md)                      | Public projector and CSR client (SSR the data, not the components)                                           | accepted   |
| [0042](adr/0042-emacs-org-atom-mapping-struct-seam.md)                   | Emacs org→atom mapping: struct seam, `dom-print` serialization, Emacs 29.1 floor                             | accepted   |
| [0043](adr/0043-quick-xml-fork-patch.md)                                 | quick-xml advisory: fork + git-patch bridge (RUSTSEC-2026-0194/0195)                                         | superseded |
| [0044](adr/0044-authenticated-owner-flash-free-enhancement.md)           | Authenticated-owner flash-free enhancement (pre-paint marker + additive decoration)                          | accepted   |
| [0045](adr/0045-emacs-media-content-src.md)                              | Emacs client harvests media URLs from the response `<content src>`                                           | accepted   |
| [0046](adr/0046-test-support-seed-binary.md)                             | A `test-support` binary that links `storage` for out-of-process e2e seeding                                  | accepted   |
| [0047](adr/0047-emacs-publish-orchestration.md)                          | The Emacs Publish Orchestration — Multi-Blog Config via Dynamic Specials, ID-First Safe-to-Resume Write-Back | accepted   |
| [0048](adr/0048-adr-out-of-git-draft-workflow.md)                        | ADRs drafted out of git, numbered at ship                                                                    | accepted   |
| [0049](adr/0049-app-driven-scoped-server-diagnostics.md)                 | App-driven scoped server-diagnostics capture                                                                 | accepted   |
| [0050](adr/0050-stateless-coverage-gate.md)                              | Stateless coverage gate — `cov:ignore` + `unreachable!` exemption + CRAP threshold                           | accepted   |
| [0051](adr/0051-single-playwright-config.md)                             | One Playwright config for host and CI                                                                        | accepted   |
| [0052](adr/0052-devtool-unifies-static-checks.md)                        | devtool is the single implementation of the non-compiling static checks                                      | accepted   |
| [0053](adr/0053-storage-test-homing-and-dual-backend.md)                 | Storage test homing and the dual-backend presumption                                                         | accepted   |
| [0054](adr/0054-backup-test-homing-and-uniform-restore-failure.md)       | Backup test homing and the uniform restore-failure contract                                                  | accepted   |
| [0055](adr/0055-web-host-wasm-boundary-module-level.md)                  | web host/wasm boundary is module-level, not line-level                                                       | superseded |
| [0056](adr/0056-web-canonical-colocated-leptos.md)                       | web converges on the canonical co-located Leptos CSR layout                                                  | superseded |
| [0057](adr/0057-e2e-capture-dir-contract.md)                             | Single `JAUNDER_CAPTURE_DIR` output-dir contract for e2e capture                                             | accepted   |
| [0058](adr/0058-host-crate-layering.md)                                  | A `host` crate for strictly-host-focused shared code                                                         | accepted   |
| [0059](adr/0059-thin-web-shell-error-layering.md)                        | The thin web shell and the T1→T2→T3 error pipeline                                                           | accepted   |
| [0060](adr/0060-web-invalidator-revalidation-idiom.md)                   | web revalidation goes through the `Invalidator` primitive, not `action.version()`                            | accepted   |
| [0061](adr/0061-web-keyed-list-reactive-store.md)                        | Web keyed lists render via a reactive Store, patch-fed                                                       | accepted   |
| [0062](adr/0062-macros-crate-proc-macro-home.md)                         | A `macros` crate as the workspace's proc-macro home                                                          | accepted   |
| [0063](adr/0063-domain-value-newtype-convention.md)                      | Domain-value newtypes — when to introduce one, and the standard trailer                                      | accepted   |
| [0064](adr/0064-backup-target-auto-derivation.md)                        | Backup target set auto-derived from the live schema; restore defers FK checks                                | accepted   |
| [0065](adr/0065-client-side-domain-validation.md)                        | Typed `#[server]` wire args with client-side pre-validation via the shared newtype                           | accepted   |
| [0066](adr/0066-server-fn-test-registrar-guard.md)                       | Guard the server-fn test registrar with an xtask check                                                       | accepted   |
| [0067](adr/0067-server-integration-tests-one-binary.md)                  | Server integration tests are one binary                                                                      | accepted   |
| [0068](adr/0068-tag-identity-label-split.md)                             | A domain value with a canonical identity and a preserved label is two newtypes, not one                      | accepted   |
| [0069](adr/0069-client-crate-wasm-only-home.md)                          | `client` crate — the wasm-only browser-infrastructure home                                                   | accepted   |
| [0070](adr/0070-web-vertical-wasm-only-component-files.md)               | web verticals split host/wasm at the file level — wasm-only `component.rs`                                   | accepted   |
| [0071](adr/0071-sqlx-string-newtype-bridge.md)                           | Transparent sqlx bridge for domain newtypes                                                                  | accepted   |
| [0072](adr/0072-timestamps-cross-boundary-as-utcinstant.md)              | Timestamps cross the web boundary as a `UtcInstant` newtype (chrono is already in the wasm bundle)           | accepted   |
| [0073](adr/0073-url-crate-for-absolute-url-normalization.md)             | The `url` crate is the sanctioned absolute-URL normalizer, and it enters the `common`/wasm graph             | accepted   |
| [0074](adr/0074-str-enum-trailer.md)                                     | `StrEnum` derive — the standard string-enum trailer                                                          | superseded |
| [0075](adr/0075-adopt-strum-retire-str-enum.md)                          | Adopt `strum` for closed string enums; retire the bespoke `StrEnum` derive                                   | accepted   |
| [0076](adr/0076-no-full-load-spa-navigation.md)                          | No in-app full document loads; `~`-prefixed SPA user namespace                                               | accepted   |
| [0077](adr/0077-adopt-github-merge-queue.md)                             | Adopt a GitHub merge queue for main                                                                          | accepted   |
| [0078](adr/0078-reactive-store-domain-newtype-fields.md)                 | Domain newtypes in reactive-store rows via the `Patch` derive's `#[patch]` escape hatch                      | accepted   |
| [0079](adr/0079-rendered-html-sanitization.md)                           | `RenderedHtml` carries a sanitization invariant, via two named doors                                         | accepted   |
| [0080](adr/0080-media-path-naming-correspondence.md)                     | Media path naming — one layout, percent-encoded, URL-identical on disk                                       | accepted   |
| [0081](adr/0081-empirical-server-fn-flow-coverage.md)                    | Server-fn flow coverage is derived from e2e traces, not asserted                                             | accepted   |
| [0082](adr/0082-server-fn-wire-namespace.md)                             | Server-fn wire URLs are `/api/<vertical>/<op>`, derived and macro-written                                    | accepted   |
| [0083](adr/0083-reactive-paint-fold.md)                                  | Reactive components paint from a host-tested decision fold                                                   | accepted   |
| [0084](adr/0084-media-filename-encoded-canonical.md)                     | Media filename — the encoded form is canonical, with a proffered inbound twin                                | accepted   |
| [0085](adr/0085-static-type-safety-gates-enumerate.md)                   | Static type-safety gates enumerate, they do not search                                                       | accepted   |
| [0086](adr/0086-enforced-thin-component-budget.md)                       | Component thinness is enforced, not assumed                                                                  | accepted   |
| [0087](adr/0087-xtask-github-pr-observation.md)                          | xtask observes the CI/merge system, with `gh` as its transport                                               | accepted   |
| [0088](adr/0088-promotion-is-the-acceptance-event.md)                    | Delegate AtomPub Atom document I/O to `atom_syndication`; retire the fork bridge                             | accepted   |
| [0089](adr/0089-upstream-atom-document-io.md)                            | Delegate AtomPub Atom document I/O to `atom_syndication`; retire the fork bridge                             | accepted   |
| [0090](adr/0090-media-references-extracted-at-render.md)                 | A post's media references are derived from its sanitized HTML, never supplied                                | accepted   |
| [0091](adr/0091-text-enum-closed-string-enum-convention.md)              | `#[text_enum]` owns the closed-string-enum convention                                                        | accepted   |
| [0092](adr/0092-sqlite-bounded-write-lock-occupancy.md)                  | Bounded write-lock occupancy on the SQLite path                                                              | accepted   |
| [0093](adr/0093-web-render-html-macro.md)                                | The web render layer builds markup with maud, not `format!`                                                  | accepted   |
| [0094](adr/0094-gate-exemptions-in-source-markers.md)                    | Gate exemptions are in-source site markers                                                                   | accepted   |
| [0095](adr/0095-doctest-gate-enumerates-the-fence-population.md)         | The doctest gate enumerates the fence population                                                             | accepted   |
| [0096](adr/0096-e2e-trace-capture-vs-attribution.md)                     | E2e perf capture is separate from trace attribution, under a lifecycle envelope                              | accepted   |
| [0097](adr/0097-post-dto-content-weight-axis.md)                         | Post DTOs are named for the content weight they carry                                                        | accepted   |
| [0098](adr/0098-e2e-seeded-auth.md)                                      | e2e provisions auth by seeding, not by driving the UI                                                        | accepted   |
| [0099](adr/0099-e2e-does-not-pre-warm.md)                                | The e2e suite does not pre-warm                                                                              | accepted   |
| [0100](adr/0100-measurement-frames-are-not-mixed.md)                     | Browser measurements are decomposed only in the document frame                                               | accepted   |
| [0101](adr/0101-infallible-kind-is-invariant-first.md)                   | The infallible newtype kind is invariant-first, and a trusted door can be typed away                         | accepted   |
| [0102](adr/0102-config-key-closed-registry.md)                           | Config keys are a closed registry carrying validators                                                        | accepted   |
| [0103](adr/0103-prefer-real-harness-over-mirroring-fake.md)              | Prefer the real harness over a fake that mirrors backend behaviour                                           | accepted   |
| [0104](adr/0104-edition-2024-unsafe-env-and-precise-capturing.md)        | Edition 2024 has one audited `unsafe` env seam, and borrowing views capture precisely                        | accepted   |
| [0105](adr/0105-post-body-non-blank-invariant.md)                        | A post body has a non-blank invariant, and normalization is format-aware                                     | accepted   |
| [0106](adr/0106-wasm-raw-size-budget.md)                                 | The wasm size budget is on raw bytes, not compressed                                                         | accepted   |
| [0107](adr/0107-web-session-establishment-is-cookie-only.md)             | Web session establishment is cookie-only                                                                     | accepted   |
| [0108](adr/0108-absence-is-named-at-its-source.md)                       | Absence is named where it can occur                                                                          | accepted   |
| [0109](adr/0109-cross-language-literal-agreement.md)                     | Cross-language literal agreement is enforced by a declared pair table                                        | accepted   |
| [0110](adr/0110-gate-population-membership-is-structural.md)             | A gate's population membership is structural, and must fail closed                                           | accepted   |
| [0111](adr/0111-e2e-one-boot-per-page.md)                                | The e2e suite boots each page once                                                                           | accepted   |
| [0112](adr/0112-role-tagged-site-urls.md)                                | Role-tagged site URLs                                                                                        | accepted   |
| [0113](adr/0113-submit-gate-owns-its-parse.md)                           | A submit gate owns its parse                                                                                 | accepted   |
| [0114](adr/0114-absent-user-timing-equalization.md)                      | Absent-user timing equalization via a dummy Argon2 hash                                                      | accepted   |
| [0115](adr/0115-clear-then-load-restore.md)                              | Restore clears every table before loading any                                                                | accepted   |
| [0116](adr/0116-coverage-probe-dirty-tree-workaround.md)                 | The coverage probe dirties an excluded file to defeat shallow-clone eval failures                            | accepted   |
| [0117](adr/0117-labelled-takes-erased-signals.md)                        | `Labelled` takes erased validity signals, not `Field<T>`                                                     | accepted   |
| [0118](adr/0118-leptosfmt-pinned-past-release.md)                        | leptosfmt is pinned past its last release                                                                    | accepted   |
| [0119](adr/0119-lettre-fork-pinned-by-rev.md)                            | lettre is patched to a jaunder-org fork, pinned by rev                                                       | superseded |
| [0120](adr/0120-no-endpoint-drift-check.md)                              | The server-fn snapshot gate carries no endpoint-drift check                                                  | accepted   |
| [0121](adr/0121-no-wasm-preload.md)                                      | No `<link rel="preload">` for the wasm bundle                                                                | accepted   |
| [0122](adr/0122-one-bad-row-must-not-stop-the-scan.md)                   | One bad row must not stop the scan                                                                           | accepted   |
| [0123](adr/0123-rendered-html-storage-decode.md)                         | RenderedHtml decodes via a plain sqlx bridge, without sanitizing                                             | accepted   |
| [0124](adr/0124-rstest-reuse-cross-module-templates.md)                  | rstest_reuse templates resolve cross-module by bare name                                                     | accepted   |
| [0125](adr/0125-slug-ordered-tag-lock-acquisition.md)                    | Slug-ordered tag lock acquisition                                                                            | accepted   |
| [0126](adr/0126-sqlx-sqlite-busy-handler-threading.md)                   | sqlx-sqlite busy-handler blocking is thread-scoped, not runtime-scoped                                       | accepted   |
| [0127](adr/0127-architecture-view-materialized-from-adrs.md)             | ADRs are immutable decision events; ARCHITECTURE.md is the materialized view                                 | accepted   |
| [0128](adr/0128-mod-rs-assembles-module-surface.md)                      | `mod.rs` assembles the module surface and holds no items                                                     | accepted   |
| [0129](adr/0129-request-aggregate-server-function-inputs.md)             | Cohesive request aggregates at server-function boundaries                                                    | accepted   |
| [0130](adr/0130-current-publication-state-slug-freeze.md)                | Slug Freeze Follows Current Publication State                                                                | accepted   |
| [0131](adr/0131-test-only-cheap-kdf-fails-closed.md)                     | Test-only cheap KDF fails closed                                                                             | accepted   |
| [0132](adr/0132-explicit-authorization-replaces-session-cookie.md)       | Explicit Authorization replaces ambient session state                                                        | accepted   |
| [0133](adr/0133-hash-bearer-tokens-before-persistence.md)                | Hash bearer-equivalent tokens before persistence                                                             | accepted   |
| [0134](adr/0134-lowercase-canonical-usernames.md)                        | Lowercase-canonical usernames                                                                                | accepted   |
| [0135](adr/0135-pr-watch-actionable-handoff.md)                          | PR observation stops at the next caller-actionable state                                                     | accepted   |
| [0136](adr/0136-local-post-lifecycle.md)                                 | Retain local Posts through soft deletion and full revisions                                                  | accepted   |
| [0137](adr/0137-publisher-side-websub.md)                                | Publish Syndication Feed changes through WebSub                                                              | accepted   |
| [0138](adr/0138-syndication-feed-http-validation.md)                     | Validate cached Syndication Feed representations conditionally                                               | accepted   |
| [0139](adr/0139-syndication-feed-hybrid-window.md)                       | Select Syndication Feed items with a hybrid window                                                           | accepted   |
| [0140](adr/0140-strict-media-address-extraction.md)                      | The public media route extracts one strict validated address                                                 | accepted   |
| [0141](adr/0141-cargo-workspace-execution-boundaries.md)                 | Cargo Workspace Execution Boundaries and Compensating Host Tests                                             | accepted   |
| [0142](adr/0142-declarative-nixos-deployment-package-outputs.md)         | Declarative NixOS Deployment and Package Outputs                                                             | accepted   |
| [0143](adr/0143-emacs-auth-source-app-password-storage.md)               | Emacs auth-source App Password Storage                                                                       | accepted   |
| [0144](adr/0144-process-configuration-cli-contract.md)                   | Process Configuration and CLI Contract                                                                       | accepted   |
| [0145](adr/0145-sandbox-cargo-deny-skips-advisories.md)                  | Sandboxed cargo-deny skips advisories                                                                        | accepted   |
| [0146](adr/0146-devtool-owns-compiling-static-check-definitions.md)      | devtool owns compiling static-check definitions across host and Nix                                          | accepted   |
| [0147](adr/0147-decision-path-observability.md)                          | Decision-Path Observability                                                                                  | accepted   |
| [0151](adr/0151-subscriber-reference-invariant.md)                       | Subscriber references are non-blank validated identities                                                     | accepted   |
| [0152](adr/0152-adr-numbering-happens-after-merge.md)                    | ADR numbering happens after feature merge                                                                    | accepted   |
| [0153](adr/0153-storage-owned-instants.md)                               | Media references retain URL origin                                                                           | accepted   |
| [0154](adr/0154-media-reference-live-ownership.md)                       | Verify media-reference ownership through instance identity                                                   | accepted   |
| [0155](adr/0155-server-side-org-metadata-block.md)                       | Server-Side Org Metadata Block Canonicalization                                                              | accepted   |
| [0156](adr/0156-sink-specific-telemetry-interfaces.md)                   | Sink-Specific Telemetry Interfaces                                                                           | accepted   |
| [0157](adr/0157-inline-only-atompub-category-discovery.md)               | Keep AtomPub category discovery inline                                                                       | accepted   |
| [0158](adr/0158-peripheral-process-configuration.md)                     | Process environment is resolved at the periphery                                                             | accepted   |
| [0159](adr/0159-common-host-target-closure.md)                           | Close `common` and `host` by target reachability                                                             | accepted   |
| [0160](adr/0160-emacs-pulled-media-local-copies.md)                      | Emacs pull stores durable local media copies                                                                 | accepted   |
| [0161](adr/0161-devtool-owns-ast-grep-enforcement.md)                    | devtool owns ast-grep rule enforcement                                                                       | accepted   |
| [0162](adr/0162-elisp-stateless-coverage-gate.md)                        | Elisp stateless coverage gate                                                                                | accepted   |
| [0163](adr/0163-sqlx-decode-approval-is-type-only.md)                    | SQLx decode approval is type-only                                                                            | accepted   |
| [0164](adr/0164-structural-write-scopes-and-mutation-outcomes.md)        | Structural Write Scopes and Mutation Outcomes                                                                | accepted   |
| [0165](adr/0165-playwright-report-defines-trace-gate-population.md)      | Playwright report defines trace-gate population                                                              | accepted   |
| [0166](adr/0166-account-mutations-compose-storage-primitives.md)         | Account Mutations Compose Storage Primitives                                                                 | accepted   |
| [0167](adr/0167-bounded-transient-data-retention.md)                     | Bound retention for transient data                                                                           | accepted   |
| [0168](adr/0168-isolated-e2e-browser-diagnostic-payloads.md)             | Allow synthetic browser diagnostic payloads in isolated E2E telemetry                                        | accepted   |
| [0169](adr/0169-typed-storage-bind-admission.md)                         | Typed storage bind admission                                                                                 | accepted   |
| [0170](adr/0170-typed-test-site-config-baseline.md)                      | Use a typed site-config baseline for dual-backend tests                                                      | accepted   |
| [0171](adr/0171-explicit-post-land-cleanup-command.md)                   | Explicit post-land cleanup command                                                                           | accepted   |
| [0172](adr/0172-temporary-atom-namespace-fork.md)                        | Temporary Atom namespace-aware fork                                                                          | accepted   |
| [0173](adr/0173-publisher-generation-gate.md)                            | Fence publisher work with durable hub generations and a kernel gate                                          | accepted   |
| [0174](adr/0174-backup-format-and-schema-compatibility.md)               | Backup format and schema compatibility                                                                       | accepted   |
| [0175](adr/0175-content-addressed-csr-bundle-manifest.md)                | The CSR bundle manifest owns content-addressed asset identity                                                | accepted   |
| [0176](adr/0176-media-upload-capability-is-site-wide.md)                 | Media Upload Capability Is Site-Wide                                                                         | accepted   |
| [0177](adr/0177-registration-policy-separates-invitation-authority.md)   | Registration Policy Separates Invitation Authority                                                           | accepted   |
| [0178](adr/0178-split-hermetic-static-check-boundaries.md)               | Split hermetic static checks at the documentation boundary                                                   | accepted   |
| [0179](adr/0179-rendered-html-media-elements.md)                         | Rendered HTML admits bounded media elements                                                                  | accepted   |
| [0180](adr/0180-host-ux-sandbox-lifecycle.md)                            | Host UX Sandboxes Own Persistent Workspace Lifecycles                                                        | accepted   |
| [0181](adr/0181-identity-verified-local-shutdown.md)                     | Identity-verified local shutdown                                                                             | accepted   |
| [0182](adr/0182-jiff-time-model.md)                                      | Jiff time model                                                                                              | accepted   |
| [0183](adr/0183-per-user-media-records-from-local-post-references.md)    | Per-user Media Records from local Post references                                                            | accepted   |
| [0184](adr/0184-css-package-public-themes.md)                            | Custom public themes are scoped CSS packages                                                                 | accepted   |
| [0185](adr/0185-reason-bearing-coverage-exceptions.md)                   | Reason-bearing Rust coverage exceptions                                                                      | accepted   |
| [0186](adr/0186-classified-saved-post-for-creation.md)                   | Creation returns a classified Saved Post extension                                                           | accepted   |
| [0187](adr/0187-strict-new-post-local-publication-time.md)               | New-Post publication time rejects nonexistent local times                                                    | accepted   |
| [0188](adr/0188-trusted-post-actions-use-css-anchors.md)                 | Trusted Post Actions Use CSS Anchor Positioning                                                              | accepted   |
| [0189](adr/0189-wordpress-compatible-permalink-alias.md)                 | WordPress-compatible permalink alias                                                                         | accepted   |
| [0190](adr/0190-web-post-timeline-ordering.md)                           | Web Post timelines order by publication time                                                                 | accepted   |
| [0191](adr/0191-emacs-protocol-client-flake-package-output.md)           | Emacs Protocol Client Flake Package Output                                                                   | accepted   |
| [0192](adr/0192-split-ci-non-e2e-validation-lanes.md)                    | Split CI non-e2e validation into core and coverage lanes                                                     | accepted   |
| [0193](adr/0193-authenticated-root-redirects-home.md)                    | Authenticated root visits redirect to Home                                                                   | accepted   |
| [0194](adr/0194-passkeys-are-additive-cookie-session-credentials.md)     | Passkeys are additive cookie-Session credentials                                                             | accepted   |
| [0195](adr/0195-dynamic-pr-check-classification.md)                      | Classify PR check failures from the workflow dependency graph                                                | superseded |
| [0196](adr/0196-single-host-nixos-deployment-stack.md)                   | Single-Host NixOS Deployment Stack                                                                           | accepted   |
| [0197](adr/0197-theme-repository-authoring-contract.md)                  | Theme repositories use the Jaunder CLI for canonical artifacts                                               | accepted   |
| [0198](adr/0198-active-workflow-incomplete-pr-evidence.md)               | Active-workflow missing PR targets are incomplete evidence                                                   | superseded |
| [0199](adr/0199-durable-atompub-create-intent.md)                        | Make AtomPub create intent durable across client restarts                                                    | accepted   |
| [0200](adr/0200-revalidated-matched-post-pull.md)                        | Permit revalidated replacement when pulling a matched Post                                                   | accepted   |
| [0201](adr/0201-emacs-local-post-link-round-trip.md)                     | Emacs Local Post Links Round-Trip Through Canonical URLs                                                     | accepted   |
| [0202](adr/0202-bounded-post-shortcode-embeds.md)                        | Bounded Post Shortcodes Produce Trusted Provider Embeds                                                      | accepted   |
| [0203](adr/0203-distribute-ci-validation-and-firefox-e2e-lanes.md)       | Distribute CI validation and Firefox E2E through retained lane catalogs                                      | accepted   |
| [0204](adr/0204-persist-inline-rendered-post-titles.md)                  | Persist inline-rendered Post titles                                                                          | accepted   |
| [0205](adr/0205-trusted-proxy-client-ip.md)                              | Trusted proxy client-IP derivation                                                                           | accepted   |
| [0206](adr/0206-user-wide-current-content-rights.md)                     | User-wide current Content Rights                                                                             | accepted   |
| [0207](adr/0207-atompub-post-audience-round-trip.md)                     | AtomPub Post Audience Round-Trip                                                                             | accepted   |
| [0208](adr/0208-active-post-slug-uniqueness.md)                          | Active Post slug uniqueness and historical permalink aliases                                                 | accepted   |
| [0209](adr/0209-atompub-collection-member-etags.md)                      | Publish Member ETags in AtomPub Collection Entries                                                           | accepted   |
| [0210](adr/0210-atompub-conditional-etag-delivery.md)                    | Preserve AtomPub Post validators across response encoders                                                    | accepted   |
| [0211](adr/0211-emacs-reconciliation-conflict-resolution.md)             | Resolve Emacs Post Conflicts with Explicit, Revalidated Choices                                              | accepted   |
| [0212](adr/0212-hierarchical-default-audience.md)                        | Hierarchical Default Audience                                                                                | accepted   |
| [0213](adr/0213-uncapped-exact-post-management-mutations.md)             | Uncapped exact Post management mutations                                                                     | accepted   |
| [0214](adr/0214-single-line-authored-post-titles.md)                     | Authored Post Titles Are One Logical Line                                                                    | accepted   |
| [0215](adr/0215-caddy-native-journald-upload.md)                         | Caddy Logs Reach VictoriaLogs Through the Native Journal Upload Receiver                                     | superseded |
| [0216](adr/0216-catalog-code-token-quality-and-refresh.md)               | Catalog-wide code token quality and repeatable projection refresh                                            | accepted   |
| [0217](adr/0217-development-artifact-lifecycle.md)                       | Keep development history out of the current source tree                                                      | accepted   |
| [0218](adr/0218-emacs-operation-scoped-collection-evidence.md)           | Own Collection evidence within Emacs reconciliation operations                                               | accepted   |
| [0219](adr/0219-emacs-verified-original-media-reuse.md)                  | Reuse verified original Media destinations on matched Org pull                                               | accepted   |
| [0220](adr/0220-explicit-one-shot-pr-reenqueue.md)                       | Explicit one-shot PR re-enqueue                                                                              | accepted   |
| [0221](adr/0221-host-code-block-highlighting-and-projection-refresh.md)  | Host code-block highlighting and resumable projection refresh                                                | accepted   |
| [0222](adr/0222-independent-log-and-trace-filtering.md)                  | Local log filtering and Collector-owned OTLP retention                                                       | accepted   |
| [0223](adr/0223-native-image-upload-preparation.md)                      | Prepare image uploads privately before assigning stored identity                                             | accepted   |
| [0224](adr/0224-native-otlp-process-logs.md)                             | Native OTLP Process Logs                                                                                     | accepted   |
| [0225](adr/0225-nix-cached-host-tooling.md)                              | Nix owns cached host-tooling and qualification provenance                                                    | accepted   |
| [0226](adr/0226-offline-code-migration-queue.md)                         | SQLx-triggered offline Rust migrations                                                                       | accepted   |
| [0227](adr/0227-on-demand-source-invalidation-probes.md)                 | Run source-invalidation probes only on demand                                                                | accepted   |
| [0228](adr/0228-orgize-v010-special-string-export-fork.md)               | Pin Org special-string export to a focused v0.10 orgize fork                                                 | accepted   |
| [0229](adr/0229-persistent-browser-session-lifecycle.md)                 | Persistent Browser Sessions with rolling inactivity expiry                                                   | accepted   |
| [0230](adr/0230-project-license-or-later.md)                             | License Jaunder's own code under GPL version 3 or later                                                      | accepted   |
| [0231](adr/0231-rendered-html-proof-without-standalone-compiler-gate.md) | RenderedHtml proof without a standalone compiler gate                                                        | accepted   |
| [0232](adr/0232-runtime-observability-credentials.md)                    | Runtime observability credentials with private refreshable copies                                            | accepted   |
| [0233](adr/0233-sqlx-query-log-diagnostics.md)                           | Retain SQLx query diagnostics in native logs                                                                 | accepted   |
| [0234](adr/0234-supported-nix-platform-and-browser-boundaries.md)        | Supported Nix Platform and Browser Boundaries                                                                | accepted   |
| [0235](adr/0235-unified-theme-and-application-assets.md)                 | Unify bundled themes and application styling asset delivery                                                  | accepted   |
| [0236](adr/0236-csr-vite-content-addressed-assets.md)                    | Vite owns CSR asset output and build inventory                                                               | accepted   |
| [0237](adr/0237-just-owned-gate-workflows.md)                            | Just Owns Developer Gate Workflows                                                                           | accepted   |
| [0238](adr/0238-just-e2e-workflow-ownership.md)                          | Just owns the E2E workflow entrypoint                                                                        | accepted   |
| [0239](adr/0239-qualification-workflow-ownership.md)                     | Just Owns Qualification Workflow Entry Points; Nix Owns Provenance                                           | superseded |
| [0240](adr/0240-just-frontdoors-host-pr-observer.md)                     | Just frontdoors with a host-only PR observer                                                                 | accepted   |
| [0241](adr/0241-performance-workflow-ownership.md)                       | Just and Nix Own Performance Workflow Orchestration                                                          | accepted   |
| [0242](adr/0242-adr-promoter-host-tool-extraction.md)                    | Nix-Selected Python ADR Promoter                                                                             | accepted   |
| [0243](adr/0243-post-publication-timezone.md)                            | A Post's publication instant is displayed in its latest editing timezone                                     | accepted   |
| [0244](adr/0244-standalone-ux-sandbox-lifecycle.md)                      | A focused standalone host UX sandbox owner                                                                   | accepted   |
| [0245](adr/0245-canonical-comparable-instants.md)                        | Canonical comparable instants belong to the existing time wrapper                                            | accepted   |
| [0246](adr/0246-retire-xtask-devtool-endpoints.md)                       | Simplify Residual Tooling Capabilities and Retire Obsolete Endpoints                                         | accepted   |
| [0247](adr/0247-host-tool-json-report-contract.md)                       | Host tools report one JSON document on stdout                                                                | accepted   |
| [0248](adr/0248-retire-nix-source-invalidation-matrix-probe.md)          | Retire the Nix source-invalidation matrix probe                                                              | accepted   |
| [0249](adr/0249-pg-run-python-unix-socket.md)                            | Throwaway test PostgreSQL is a Python script over a Unix socket                                              | accepted   |
| [0250](adr/0250-graceful-shutdown-takes-a-final-backup.md)               | Graceful shutdown takes a final backup                                                                       | accepted   |
| [0251](adr/0251-dev-runner-replaces-just.md)                             | A Python `dev` runner with OpenTelemetry tracing replaces Just                                               | accepted   |
| [0252](adr/0252-substitutable-static-verdicts.md)                        | Static verdicts may be substituted; coverage and e2e may not                                                 | superseded |
| [0253](adr/0253-split-chromium-e2e-lanes.md)                             | Split Chromium E2E lanes and reconcile flow coverage                                                         | accepted   |
| [0254](adr/0254-dev-trace-step-accounting.md)                            | Dev trace spans time one thing each and account for the CI job                                               | accepted   |
| [0255](adr/0255-ci-clippy-verdict-from-nix.md)                           | CI takes its Clippy verdict from Nix                                                                         | accepted   |
| [0256](adr/0256-kache-compile-cache.md)                                  | kache replaces sccache as the host compile cache                                                             | accepted   |
| [0257](adr/0257-html5ever-parser-stepping-dropped-at-log-bridge.md)      | html5ever parser stepping records are dropped at the log bridge                                              | accepted   |
| [0258](adr/0258-dev-runs-nix-built-host-tools.md)                        | `dev` runs Nix-built host tools                                                                              | accepted   |
| [0259](adr/0259-devtool-retirement-owners.md)                            | Devtool retirement: experiment endpoints retired, owners named, tools kept out of the product source         | accepted   |
| [0260](adr/0260-merge-queue-verdict-covers-landed-commit.md)             | A merge-queue verdict covers the commit it lands                                                             | accepted   |
| [0261](adr/0261-tool-language-by-maintainability.md)                     | Infrastructure language is chosen by maintainability                                                         | accepted   |
| [0262](adr/0262-serial-theme-e2e-lane-and-weighted-shards.md)            | Give the Theme specs their own serial E2E lane and weight ordinary shards                                    | accepted   |
| [0263](adr/0263-dev-traces-producer-timed-phases.md)                     | Dev traces the phases a sandboxed producer timed itself                                                      | accepted   |
| [0264](adr/0264-pr-watch-native-python-observer.md)                      | PR observation is a native `dev pr-watch` with membership-based early failure                                | accepted   |
| [0265](adr/0265-upgrade-test.md)                                         | An upgrade test replaces deployment qualification                                                            | accepted   |
| [0266](adr/0266-ci-documentation-only-scope.md)                          | CI runs only the documentation checks for a Markdown-only change                                             | accepted   |
| [0267](adr/0267-ci-honours-non-substitutable-verdicts.md)                | CI honours non-substitutable verdicts, and dev checks they ran                                               | accepted   |
| [0268](adr/0268-narrow-repository-policy.md)                             | Narrow repository-policy to source contracts and documentation checks                                        | accepted   |
| [0269](adr/0269-per-worker-e2e-server-instances.md)                      | Every Playwright worker owns its own E2E server instance                                                     | accepted   |
| [0270](adr/0270-perf-data-python-reads-validated-data.md)                | Performance host work is Python that reads already-validated data                                            | accepted   |
| [0271](adr/0271-dev-trace-shows-e2e-capture-spans.md)                    | Dev traces show an e2e lane's capture spans                                                                  | accepted   |
| [0272](adr/0272-e2e-duration-pressure-is-a-signal.md)                    | E2E duration pressure is a reported signal; only a timeout fails                                             | accepted   |
| [0273](adr/0273-prepush-takes-shared-static-verdicts.md)                 | Pre-push takes reusable static verdicts from Nix                                                             | accepted   |
| [0274](adr/0274-keep-dev-runs-at-worktree-removal.md)                    | Keep dev runs at worktree removal                                                                            | accepted   |
| [0275](adr/0275-cargo-deny-checks-every-workspace.md)                    | cargo-deny checks every Cargo workspace                                                                      | accepted   |
| [0276](adr/0276-ci-checks-advisories-on-dependency-change.md)            | CI checks advisories only on a dependency change, plus a daily scan                                          | accepted   |
| [0277](adr/0277-ci-hermetic-verdicts-not-repeated-on-host.md)            | CI does not repeat hermetic verdicts in the host lane                                                        | accepted   |
| [0278](adr/0278-dev-steps-label-their-kache-events.md)                   | Compiling dev steps label their kache events and record its counts                                           | accepted   |
| [0279](adr/0279-prepush-runs-ci-coverage-policy.md)                      | Pre-push runs the workspace tests instrumented under CI's coverage policy                                    | accepted   |
| [0280](adr/0280-create-pg-db-password-files.md)                          | `create-pg-db` takes passwords from named files                                                              | accepted   |
| [0281](adr/0281-main-and-next-integration-branches.md)                   | `main` is the release line and `next` carries later work                                                     | accepted   |
| [0282](adr/0282-scheduled-worker-loop.md)                                | Scheduled workers run one at a time on our own loop                                                          | accepted   |
| [0283](adr/0283-github-delivery-authority.md)                            | GitHub is the delivery plan and ROADMAP is navigation                                                        | accepted   |
| [0284](adr/0284-application-core-crate.md)                               | Put application decisions in a host-only core crate                                                          | superseded |
| [0285](adr/0285-host-floor-admits-workspace-leaves.md)                   | The host floor admits workspace leaf crates                                                                  | accepted   |
| [0286](adr/0286-durable-job-queue-in-the-application-database.md)        | Durable job queue in the application database                                                                | accepted   |
| [0287](adr/0287-withdraw-the-empty-application-crate.md)                 | Withdraw the empty `application` crate                                                                       | accepted   |
| [0288](adr/0288-email-validated-by-lettre-address.md)                    | Email is validated by lettre's Address                                                                       | accepted   |
| [0289](adr/0289-lettre-fork-for-the-quit-timeout.md)                     | lettre is patched to a rev-pinned fork for the QUIT timeout                                                  | accepted   |
| [0290](adr/0290-caddy-structured-log-files.md)                           | Caddy Logs Reach VictoriaLogs as Fields Through Files and the Collector                                      | accepted   |
| [0291](adr/0291-sync-next-by-rebasing-onto-main.md)                      | `next` is synced by rebasing it onto `main`                                                                  | accepted   |
| [0292](adr/0292-server-application-shape.md)                             | The server's application shape: jobs, pure decisions, no Crux                                                | accepted   |
| [0293](adr/0293-web-editor-content-etag.md)                              | Web Post editor saves are conditional on the content etag                                                    | accepted   |
| [0294](adr/0294-unix-socket-listener-and-transport-peer-trust.md)        | Unix-socket listener and Transport Peer trust                                                                | accepted   |
| [0295](adr/0295-dead-and-retriable-jobs.md)                              | Dead Jobs are deleted and logged; only retriable Jobs are kept                                               | accepted   |
| [0296](adr/0296-job-kinds-have-their-own-runner-slots.md)                | Each Job kind has its own runner slots                                                                       | accepted   |
| [0297](adr/0297-multi-instance-nixos-deployment.md)                      | Multiple isolated instances per NixOS host                                                                   | accepted   |
| [0298](adr/0298-stale-web-client-build-handshake.md)                     | Stale web clients are rejected by a build handshake                                                          | accepted   |
| [0299](adr/0299-copyright-declaration-publication-year.md)               | A Copyright Declaration carries the Post's publication year                                                  | accepted   |

<!-- adr-table:end -->

## Working documents and history

Approved specs and necessary outlines are committed before implementation, kept
through conformance review, and deleted in the final cleanup commit. Their
contents and evolution remain in Git history rather than an archive directory.
Current contracts and rationale belong in maintained guides and ADRs; execution
evidence belongs in ignored run storage or external review artifacts. See
[Artifact lifecycle](../CONTRIBUTING.md#artifact-lifecycle).
