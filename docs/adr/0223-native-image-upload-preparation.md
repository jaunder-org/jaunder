# ADR-0223: Prepare image uploads privately before assigning stored identity

- Status: accepted
- Date: 2026-10-19
- Issue: [#1702](https://github.com/jaunder-org/jaunder/issues/1702)
- Amended: 2026-12-02
  ([#2244](https://github.com/jaunder-org/jaunder/issues/2244)) — build source
  moved to the `jaunder-org/exiftool-rs` fork at the same commit; the decision
  is otherwise unchanged.
- Amended: 2026-12-02 — in-tree container walkers replace `exiftool-rs` (#2247),
  at browser display parity with it

## Context

An image can carry ordinary personal/location metadata independently of its
encoded picture. Removing it changes the stored bytes, so hashing, quota,
deduplication, public placement and Media Record creation must describe the
prepared result, not an author original. Web and AtomPub converge on the same
MediaManager; a transport-specific option would create a policy bypass.

A native job in a blocking thread cannot be stopped by dropping an async waiter.
Cancellation can also arrive after filesystem placement but before registration
or commit acknowledgement. Private input, process ownership and finalization
therefore need lifetimes independent of a request future, without extending a
database WriteScope across native or filesystem work.

## Decision

_Amended by #2247._ Metadata is removed by small in-tree container walkers, one
per covered format (JPEG, PNG, GIF, WebP, HEIF), in their own
[`image-strip` crate](../../image-strip/src/lib.rs). The crate is pure bytes in,
bytes out: it does no I/O, depends on no workspace crate, and its interface is
`strip` over a covered `Claim`; `host` runs it inside the preparation worker,
and the compiler, not review, keeps the walkers and the worker apart. No
maintained library, or pair of libraries, edits all five losslessly (#2245), and
every one is a length-prefixed container: a walker copies the parts it keeps
byte for byte and drops the rest, never decoding pixels or interpreting what it
drops. No third-party metadata editor participates in production preparation.

The shared [MediaManager](../../storage/src/media_manager.rs) requires an
explicitly injected upload preparer at composition; streamed Web and in-memory
AtomPub uploads cannot select an unprepared path. Composition roots create it
through `StorageFactory::media_manager`, which mints its three storage ports and
WriteScope and requires explicit content locks, serving identity, ownership
resolver and preparer. One private initialization seam consumes all eight
required dependencies into individual manager fields; neither a factory nor a
parts bundle is retained or used for lazy lookup. The existing test-support
boundary exposes explicit required parts only for test composition with
overridden ports/scopes. This follows
[constructor injection](0016-dependency-injection-and-appstate.md).

Detect covered image formats from controlled extensionless private bytes by
magic number (HEIF by its `ftyp` major brand), never from an author's filename
or supplied MIME, and label covered output with the detected type. Unrecognised
bytes reject as an invalid image only when the supplied or filename-derived type
names a covered format; any other input (SVG, AVIF, TIFF, non-image) is outside
this raster policy and keeps its bytes and supplied type unparsed.

Each walker keeps a list, not a delete list. Only parts it recognises as image
data or rendering controls survive, and an unknown structure that could change
decoding rejects.

The walkers must not display any upload worse in a mainstream browser than the
`exiftool-rs` adapter did. That bar was measured against it and read from the
browser sources, and it decides what survives:

- **EXIF** is rebuilt holding only Orientation and the density tags
  (`XResolution`, `YResolution`, `ResolutionUnit`,
  `PixelXDimension`/`PixelYDimension`), from which browsers derive an image's
  displayed size.
- **JPEG gain maps** keep HDR rendering.
  - The first multi-picture image that marks itself as a gain map is stripped
    the same way and appended. It is marked by a full ISO 21496-1 block, `hdrgm`
    XMP, or Apple's hdrgainmap auxiliary type.
  - The MPF index is regenerated to point at that gain map alone.
  - ISO 21496-1 blocks are cut to the size their flags define.
- **XMP** is rebuilt holding only Adobe `hdrgm` and Apple `HDRGainMap`/`apdi`
  gain-map properties with numeric, boolean or URN values, plus a regenerated
  GContainer directory on a JPEG primary.

ICC profiles, PNG gamma/sRGB/cICP and other colour chunks, transparency,
animation controls and encoded image/frame content are copied unchanged; nothing
is re-encoded, resized or converted. HEIF item data is addressed by absolute
offsets, so its Exif and XMP items are rewritten in place at their existing
length, keeping the same display tags and gain-map properties when they fit;
only known top-level and `meta` boxes and image or metadata items pass, a
user-description (`udes`) property rejects, and bytes no declared item claims
(in `mdat`, `idat`, `free` or `skip`) are zeroed. Any bad length, CRC, box size,
unsupported structure version or truncation rejects through the typed
invalid-image path (HTTP 400), never an original fallback. Output is assembled
only from chosen parts, so there is no production read-back; independent proof
belongs to tests.

The walkers accept these losses and simplifications. None changes display in
Chrome or Firefox (read from their sources). Safari's ImageIO is closed source,
so items 1 and 3 are unverified there:

1. **EXIF colour tags are dropped.** ColorSpace, white point, primaries and
   YCbCr coefficients are ignored by Chrome and Firefox, which use the kept ICC
   profile instead. Apple MakerNote HDR headroom is dropped too, as the adapter
   also did.
2. **XMP keeps only gain-map properties.**
3. **JPEG keeps one gain map.** MPF previews, stereo and other multi-picture
   secondaries, vendor trailers and a gain map listed only in GContainer are
   dropped. Browsers show only the primary, and Chrome looks for a gain map only
   when an MPF index is present.
4. **HEIF metadata is rewritten in place, not removed.** Unknown HEIF item
   properties and every image item, including thumbnails and other auxiliary
   images, still pass through. This is a recorded exposure, unlike JPEG, whose
   MPF previews are dropped.
5. **Parsing fails closed instead of a post-edit read.** Malformed covered input
   is a client error rather than a server error. Unreadable metadata within a
   well-formed container (an EXIF value pointer, XMP, an MPF index or secondary,
   or a HEIF Exif item rewritten whole) keeps nothing from that metadata rather
   than rejecting the image.
6. **Kept values are author-controlled.** Kept values such as EXIF rationals and
   dimensions, ISO 21496-1 parameters and numeric XMP values are copied as
   numbers. A determined author could encode a few hundred bytes in them. This
   is a recorded exposure, bounded by their fixed sizes and numeric form.

Receive privately, enforce the positive input/output Media size policy and strip
before assigning authoritative hash/URL/ETag/size/quota, public placement or a
Media Record. An already-clean input is a legitimate fixpoint, never a privacy
certificate. Legacy zero-length-as-empty compatibility is accepted without
forensic recovery of ignored bytes; retained ICC profile text, pixels and
filenames are not redaction targets. Never fall back to publishing an original.
Successful ordinary removal for **every** covered format remains an acceptance
condition; parse errors reject, and blanket-family rejection is not delivery.

The [process owner](../../host/src/image_privacy/process.rs) admits exactly TWO
shared active attempts immediately or returns HTTP 503 Busy, without a waiting
queue, including non-image/SVG attempts. It owns 0700 attempt directories and
0600 files under `media/tmp`, with input/output on the placement filesystem.
Launch only the SAME deployed Jaunder executable's private worker, dispatched
before ordinary server/database/logging startup. No shell, separate installed
worker, runtime tool lookup, ExifTool/Perl or network acquisition participates
in production preparation.

ONE 30-second deadline begins before child launch and includes processing,
bounded status and exit; the worker response is limited to 128 KiB before
decoding. The owner kills when necessary and WAITs/reaps before private cleanup
or slot release on cancellation, timeout, crash or failure. Success also
requires child exit acknowledgement. Bounded
[typed status/errors](../../host/src/image_privacy/wire.rs) retain underlying
processing/I/O causes without private metadata or path-bearing diagnostics.

After preparation, tracked MediaManager finalization owns the attempt, content
locks, placement, short registration WriteScope, cleanup and result handback
even when its caller disappears. Only fresh validated public files become 0644;
existing deduplicated files and author originals are not modified. Confirmed
operation failure may clean an owned fresh placement; committed or
CommitIndeterminate results must not be treated as rollback-confirmed failure
and unlinked. This preserves
[structural mutation outcomes](0164-structural-write-scopes-and-mutation-outcomes.md).
The [serve composition root](../../server/src/commands/lifecycle.rs) refuses new
work and drains private owners and finalizers before releasing its runtime lock.

## Consequences

New stored identities describe sanitized bytes; existing immutable objects and
Local Media Copies are not rewritten. Real transport/public-GET tests,
independent TEST-only metadata/payload observers (the pinned Perl ExifTool) and
real-worker lifecycle controls establish behavior; helper-only success does not.
Test oracles are not additional production editors.

Current-reference replacement is separate from historical-byte retirement.
Follow the [operator preparation/rehearsal procedure](../media-replacement.md)
without bypassing owner history, independent Media Records or global safety.
Retained revisions, caches, backups and remote copies remain distinct from a
record deletion. Dependency capability, licensing and production `x86_64-linux`
packaging remain acceptance obligations. ARM Linux is not a delivery
requirement; Apple Silicon macOS targets only the development environment,
checked periodically from committed changes rather than as a per-WIP production
package/worker or merge prerequisite. This decision grants no production
remediation or retention waiver. Update this decision's architecture projection
when its preparation, ownership or identity boundaries change.
