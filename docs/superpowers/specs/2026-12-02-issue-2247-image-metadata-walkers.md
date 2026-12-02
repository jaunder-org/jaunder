# Issue #2247 — strip upload image metadata with hand-written container walkers

## Outcome

Upload preparation removes image metadata with small per-format container
walkers in Jaunder's own code. `exiftool-rs` leaves every manifest and lock. The
existing image-privacy matrix, AtomPub media tests and browser media-privacy
spec pass, with assertions changed only where an accepted simplification below
changes the expected result. The PR reports the walkers' actual production line
count against the 700–900 estimate.

## Approach and tradeoffs

**What changes.** The worker (`host/src/image_privacy/native.rs`) stops calling
`exiftool-rs`. It calls one new module:
`strip(bytes) -> Result<Stripped, InvalidImage>`, where `Stripped` is the output
bytes and the detected MIME type. The worker process, its two-slot admission,
30-second deadline, private spool files and `MediaManager` finalization are
unchanged (ADR-0223 non-goals).

**Why custom code.** #2245 found no maintained library, or pair of libraries,
that edits all five formats losslessly. All five are length-prefixed containers.
Stripping needs only to walk the container, copy the parts we keep byte for byte
and drop the rest. It never decodes pixels or interprets what it drops. The cost
we accept is about 800 lines of parser code that we maintain. In return we drop
an unmaintained dependency whose upstream moved to embedded Perl.

**Detection and labels.** The bytes decide the format by magic number:

| Input                                                                                                                                             | Result                                            |
| ------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------- |
| JPEG / PNG / GIF / WebP / HEIF magic (HEIF = `ftyp` **major** brand `heic`, `heix`, `mif1`, `msf1`, `heim`, `heis`; all map to `image/heif`)      | strip, or reject when malformed                   |
| no covered magic, but the supplied or filename-derived type is `image/jpeg`, `image/png`, `image/gif`, `image/webp`, `image/heic` or `image/heif` | reject as invalid image                           |
| anything else (SVG, AVIF, TIFF, PDF, …)                                                                                                           | copied unchanged with its supplied type, as today |

`MediaManager` already derives the supplied and filename types. It now tells the
worker whether either names a covered type, instead of whether either starts
with `image/`. Matching ignores case and MIME parameters (`IMAGE/JPEG; q=1` is
covered). AVIF files list `mif1`/`miaf` only as compatible brands, so
major-brand detection leaves them pass-through. This replaces ADR-0223's rule
that unrecognised image-labelled input fails closed. Before, exiftool-rs's
recogniser for about 100 formats decided what was "recognised". After, only the
five covered labels must match. Garbage labelled `image/bmp` now passes through
unchanged, just as a real BMP or TIFF already did. It is never parsed.

**Keep lists, not delete lists.** Each walker emits only the parts it recognises
as image data or rendering controls. EXIF is rebuilt as a minimal TIFF holding
only IFD0 Orientation, in the source byte order. If there is no Orientation, the
EXIF block is dropped.

- **JPEG:** keep SOI, the JFIF APP0 (its embedded thumbnail is cut: thumbnail
  dimensions are set to 0 and the pixels dropped), APP2 `ICC_PROFILE` chunks,
  APP14 Adobe, DQT/DHT/DRI/SOF/DAC/SOS, scan data and EOI. Rewrite APP1 Exif.
  Drop COM, every other APPn (XMP, IPTC/APP13, MPF, FPXR, JFXX, …), and
  everything after EOI. After each scan's entropy data (skipping stuffed `FF00`
  and `RSTn`) the walker resumes marker parsing, so the same keep list applies
  to segments between progressive scans.
- **PNG:** verify every chunk CRC. Keep only `IHDR PLTE IDAT IEND` among
  critical chunks (any other critical chunk rejects), plus
  `iCCP gAMA sRGB cICP cHRM mDCv cLLi tRNS pHYs bKGD sBIT sPLT hIST acTL fcTL fdAT`.
  Rewrite `eXIf` (a bare TIFF, no `Exif\0\0` prefix). Drop text chunks, `tIME`
  and unknown ancillary chunks. Gamma and sRGB intent now survive as the
  original chunks, so the old restore-after-delete step goes away.
- **GIF:** copy the header, palettes, image descriptors, LZW data and
  graphic-control extensions. Keep only the `NETSCAPE2.0`, `ANIMEXTS1.0` and
  `ICCRGBG1` application extensions, rebuilt with only their defined sub-blocks
  (a 4-byte graphic control, a 3-byte loop block; a wrong size rejects). Drop
  comment, plain-text and other application extensions.
- **WebP:** keep `VP8X ANIM ANMF VP8 VP8L ALPH ICCP`, with `VP8X` and `ANIM` cut
  to their defined 10 and 6 bytes; inside each `ANMF` keep only `ALPH VP8 VP8L`
  and fix its size. Rewrite `EXIF` (input may carry an `Exif\0\0` prefix; output
  is a bare TIFF). Drop `XMP ` and unknown chunks. Fix the VP8X EXIF/XMP flag
  bits and the RIFF size.
- **HEIF:** offsets cannot move, so HEIF is blanked in place rather than
  rebuilt, and the walker bounds what it lets through:
  - Top-level boxes: only `ftyp meta mdat free skip`. Anything else (`moov` in
    sequence brands, `uuid`, …) rejects. `meta` (version 0) may hold only
    `hdlr pitm iloc iinf iref iprp idat dinf grpl`; `xml `, `bxml` and unknown
    children reject. `hdlr` must be `pict` and its name is zeroed; `dinf` may
    hold only self-contained `url ` references.
  - Bytes in `mdat`, `idat`, `free` and `skip` that no `iinf`-declared item
    claims are zeroed in place.
  - Items (`iinf`): image and derived types
    (`hvc1 hvt1 av01 jpeg unci grid iden iovl tmap`) are untouched. `Exif` and
    `mime` items of type `application/rdf+xml` are blanked. Any other item type,
    including `uri ` and other `mime` items, rejects.
  - Properties: `udes` (user description) rejects. Other properties, including
    `colr clap irot ispe hvcC`, are untouched. Unknown properties pass; the ADR
    records this as a remaining exposure.
  - A metadata item must lie wholly in `mdat`/`idat` and overlap no other
    metadata item, or the file rejects.
  - Exif blanking keeps the 4-byte header offset, and a skipped `Exif\0\0`
    prefix (any other skipped bytes are zeroed). At 4+offset it writes a TIFF
    header with an empty IFD0, then zeroes the rest. An offset outside the item
    rejects.
  - XMP blanking writes `<x:xmpmeta xmlns:x="adobe:ns:meta/"/>` padded with
    spaces, or all spaces if the item is too short to hold it.
  - `iloc`: construction method 0 (`mdat`, file offsets) and 1 (`idat`) are
    supported, with every extent of an item blanked. Method 2,
    `data_reference_index != 0`, and an extent outside the file reject.

**Fail closed.** A bad length, CRC, box size, unsupported box/structure version,
missing terminator or truncation is an invalid image, and the upload is
rejected. Nothing falls back to the original. There is no production read-back,
because the output is assembled only from chosen parts.

**Error shape.** A parse failure reuses the existing `InvalidImage` error, which
`MediaManager` already maps to HTTP 400 "invalid image". So `PreparationError`
and the worker wire `Failure` both lose `Native`/`NativeIo`, the
exiftool-specific variants and `Verification`. They keep `InvalidImage`, `Io`,
`Protocol` and the process-owner variants. Worker and owner come from the same
executable, so the wire format needs no compatibility. Structural test fallout:

- The `VerificationFailure` worker test mode becomes an `InvalidImage` mode.
  `media_upload_boundaries` follows it.
- The `media_handlers` assertion on `Native(_)` and its source chain, and the
  `process.rs` wire decoding tests, move to the remaining variants.
- `atompub_media`'s broken-JPEG upload now returns 400 instead of 500.
- `web_media`'s PDF uploaded under an `image/jpeg` label now rejects with 400
  instead of passing through, as the label rule above requires.

These are the only assertion changes not caused by a simplification below.

**ADR-0223 amendment** (with its `docs/ARCHITECTURE.md` projection via
`jaunder-adr-projection`). Replace the `exiftool-rs` source and selection text
with the walker decision. Record the label rule above. Record the accepted
simplifications, each to be evaluated in the add-back follow-up:

1. EXIF reduced to Orientation only in JPEG/PNG/WebP. In HEIF it is emptied,
   because HEIF orientation lives in `irot`.
2. All XMP dropped, which loses Ultra HDR gain-map discoverability.
3. JPEG cut at EOI: MPF previews, gain maps and trailers are dropped.
4. HEIF Exif and XMP blanked in place rather than removed. Unknown HEIF item
   properties pass through (remaining exposure).
5. The post-edit read is replaced by fail-closed parsing. Malformed covered
   input is a 400 invalid image rather than a 500.

## Acceptance

Proof to execute:

- `upload_then_serve_removes_ordinary_jpeg_metadata` and every
  `upload_then_serve_preserves_image_fidelity` case pass on both backends. So do
  the AtomPub media and media-replacement tests, `media_upload_boundaries`,
  `media_handlers`, the `end2end/tests/media-privacy.spec.ts` browser spec, and
  an e2e SVG upload (`post-image-fit.spec.ts`). The PR lists any changed
  assertion and the simplification that caused it.
- New fixtures, admitted in the fixtures README with SHA256s, and checked by the
  test-only Perl ExifTool:
  - a JPEG with an MPF preview and trailing bytes after EOI; after upload,
    neither is present;
  - a HEIC with Exif and XMP items in `idat`; after upload, they are blank and
    `ImageDataHash` is unchanged.
- Per-walker malformed-input unit tests. Every reject site has its own
  deterministic test (truncated, overlong length, bad CRC, bad box size,
  unsupported version, `iloc` method 2, disallowed box, item or property,
  missing terminator, bad VP8X, …), each returning `Err`. Coverage then
  satisfies ADR-0050's every-line rule without relying on seeded mutants. Each
  function stays at CRAP ≤ 30.
- A label-rule test: garbage labelled with a covered type rejects, and garbage
  labelled `image/svg+xml` or `application/octet-stream` passes through
  unchanged.
- A robustness test in the normal suite, with no new dependency. Seeded
  truncations, byte flips and length-field corruptions of every fixture each
  either return `Err` or produce output with `strip(output) == Ok(output)`. This
  fixpoint is the metadata-free check: a walker that re-emits its own output
  unchanged found nothing to drop. No mutant may panic or take longer than 5
  seconds. Fixtures are a few KiB and the walkers are linear, so this limit
  catches loops, not slow machines.

Deliverables to commit: the module, tests and fixtures; `exiftool-rs` removed
from `host/Cargo.toml`, `Cargo.lock` and `tools/Cargo.lock`; the ADR-0223
amendment and architecture projection; and the updated fixtures README.

## Boundaries

- No restoration of dropped rendering metadata. That is the add-back follow-up,
  filed at ship.
- No coverage-guided fuzzing. That is a separate follow-up.
- AVIF stays a pass-through, as today. Extending the HEIF walker to AVIF is a
  follow-up issue, not this change.
- No change to the worker process, deadline, admission or `MediaManager`
  ownership and identity rules.
- The test-only Perl ExifTool remains the independent oracle. It is never a
  production editor.
- #2244 (switch to the fork) becomes moot when this lands. Close it as
  superseded at ship.
- No hard size gate. The line count is reported in the PR and judged at merge.
