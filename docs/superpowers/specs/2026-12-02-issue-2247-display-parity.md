# Issue #2247 addendum: browser display parity with `main`

## Goal

The hand-written walkers must not display any upload worse in a mainstream
browser than the `exiftool-rs` adapter on `main` does. Only on-screen display
counts. Photo-editor metadata (colour-space hints, print DPI) does not.

## Evidence

**Browser source**, read through GitHub mirrors (Chromium/Skia, WebKit and
Gecko):

- **Chrome/Edge render JPEG gain maps as HDR by default.**
  - Skia needs an MPF index entry ≥1 for the gain-map image.
  - It accepts ISO 21496-1 APP2 blocks, `hdrgm` XMP (`Version="1.0"`), or the
    Apple form (`apdi:AuxiliaryImageType` hdrgainmap plus
    `HDRGainMap:HDRGainMapVersion`, with optional `HDRGainMapHeadroom`).
  - The namespaces must sit on one `rdf:Description`. Scalars may be attributes
    or child text; per-channel values are `rdf:Seq`.
- **Safari** asks ImageIO for ISO and Apple gain maps.
- **Firefox** has no gain-map support.
- **Image size from EXIF**: all three browsers take an image's displayed size
  from EXIF when its density tags agree.
  - The tags are `ResolutionUnit`, `XResolution` and `YResolution` in IFD0, and
    `PixelXDimension`/`PixelYDimension` in the Exif IFD.
  - Chrome applies it to JPEG, Firefox to JPEG and PNG, and Safari to any format
    with EXIF, including HEIC.
- **Neither:**
  - EXIF colour tags: Chrome and Firefox ignore them. Safari's ImageIO is closed
    source.
  - MPO/stereo secondaries: browsers show only the primary image.

**`main` measured.** The adapter built at `origin/main` and was run as a worker
over derived fixtures. It keeps:

- **JPEG gain maps**, ISO and `hdrgm` forms alike. libultrahdr still decodes the
  outputs as HDR. The gain-map image's private EXIF and comment leak as well.
- **Density tags** in JPEG and HEIC.
- **`XMP-HDRGainMap`** in HEIC.

It deletes Apple MakerNotes.

## Scope

1. **EXIF rebuild.** It keeps Orientation, `XResolution`, `YResolution`,
   `ResolutionUnit` and the Exif IFD's `PixelXDimension`/`PixelYDimension`.
   - It applies to JPEG, PNG `eXIf`, WebP `EXIF` and, written in place, HEIF.
   - An unreadable value pointer drops that tag; it does not reject the image.
2. **JPEG gain maps.**
   - **Secondary images:** a secondary MPF image is kept only when its own
     segments mark it as a gain map: a full ISO 21496-1 block, `hdrgm:Version`,
     or the Apple hdrgainmap auxiliary type. Only the first such image is kept,
     stripped by the same walker.
   - **Primary MPF:** it is regenerated with two entries and correct sizes and
     offsets.
   - **Primary metadata:** the primary ISO version block is kept. Any primary
     `hdrgm` XMP is regenerated with a GContainer directory whose gain-map
     length is correct.
   - **No gain map kept:** the primary's MPF, ISO block and gain-map XMP are all
     dropped, as today.
3. **Gain-map XMP.**
   - Parsing uses the existing `quick-xml` dependency and is namespace-aware.
     Only the properties listed below are kept; they are regenerated in one
     canonical `rdf:Description`.
   - Values must be decimal numbers, `True`/`False`, or the Apple hdrgainmap
     URN.
   - Unparsable XMP keeps nothing; it does not reject the image.
   - This applies to JPEG APP1 XMP and, written in place, HEIF XMP items.

   | Namespace          | Properties kept                                                                       |
   | ------------------ | ------------------------------------------------------------------------------------- |
   | `hdrgm`            | Version, BaseRenditionIsHDR, GainMapMin/Max, Gamma, OffsetSDR/HDR, HDRCapacityMin/Max |
   | Apple `HDRGainMap` | HDRGainMapVersion, HDRGainMapHeadroom                                                 |
   | Apple `apdi`       | AuxiliaryImageType, NativeFormat, StoredFormat                                        |

4. **ISO 21496-1 APP2.**
   - **Version check:** the minimum version must be 0.
   - **Size:** the block is cut to the size its flags define: a 4-byte version
     block, or the full multi-channel/common-denominator layout.
   - **Short block:** a block shorter than its layout is dropped.

Accepted losses, recorded in ADR-0223:

- EXIF colour tags.
- MPF previews, stereo and other non-gain-map secondaries.
- A gain map that appears in GContainer but not in MPF.
- Apple MakerNote headroom (`main` drops it too).

## Tests

- **Fixtures:** two derived from libultrahdr 1.4.0 output, an ISO-only gain-map
  JPEG and an Ultra HDR 1.0 `hdrgm`/GContainer gain-map JPEG. Both carry a
  private EXIF witness in primary and gain map, a private XMP witness and
  144-dpi density tags.
- **HEIC fixture** with density tags and `XMP-HDRGainMap`.
- **ExifTool oracle:** private witnesses gone; density tags and gain-map XMP
  kept; MPF entry 2 extracts byte-identical to the stripped gain map; image-data
  hashes unchanged.
- **Unit tests** per new parser branch; the robustness fixpoint run covers the
  new fixtures.

## Acceptance

Existing proofs stay green. The new oracle assertions pass on both backends.
ADR-0223 lists what is kept and what is knowingly lost.
