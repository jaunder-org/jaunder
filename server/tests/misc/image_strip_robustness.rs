//! Seeded corruption of every image-privacy fixture (#2247). Each mutant must
//! either reject or yield output that strips to itself: a walker that re-emits
//! its own output unchanged found nothing left to drop. No new dependency; the
//! generator is a fixed-seed `SplitMix64`, so a failure reproduces exactly.
use std::time::{Duration, Instant};

use host::image_privacy::{Claim, strip};

const FIXTURES: [(&str, &[u8]); 15] = [
    (
        "jpeg-original",
        include_bytes!("../fixtures/image-privacy/jpeg-original.jpg"),
    ),
    (
        "jpeg-clean",
        include_bytes!("../fixtures/image-privacy/jpeg-clean.jpg"),
    ),
    (
        "jpeg-mpf-trailer",
        include_bytes!("../fixtures/image-privacy/jpeg-mpf-trailer-original.jpg"),
    ),
    (
        "png-original",
        include_bytes!("../fixtures/image-privacy/png-original.png"),
    ),
    (
        "png-color",
        include_bytes!("../fixtures/image-privacy/png-color-original.png"),
    ),
    (
        "apng-default",
        include_bytes!("../fixtures/image-privacy/apng-default-original.png"),
    ),
    (
        "apng-first",
        include_bytes!("../fixtures/image-privacy/apng-first-original.png"),
    ),
    (
        "hdr-signal",
        include_bytes!("../fixtures/image-privacy/hdr-signal.png"),
    ),
    (
        "gif-animation",
        include_bytes!("../fixtures/image-privacy/gif-animation-original.gif"),
    ),
    (
        "webp-animation",
        include_bytes!("../fixtures/image-privacy/webp-animation-original.webp"),
    ),
    (
        "heic-original",
        include_bytes!("../fixtures/image-privacy/heic-original.heic"),
    ),
    (
        "heic-idat",
        include_bytes!("../fixtures/image-privacy/heic-idat-original.heic"),
    ),
    (
        "jpeg-gainmap-iso-original",
        include_bytes!("../fixtures/image-privacy/jpeg-gainmap-iso-original.jpg"),
    ),
    (
        "jpeg-gainmap-xmp-original",
        include_bytes!("../fixtures/image-privacy/jpeg-gainmap-xmp-original.jpg"),
    ),
    (
        "heic-gainmap-density-original",
        include_bytes!("../fixtures/image-privacy/heic-gainmap-density-original.heic"),
    ),
];

const MUTANTS_PER_FIXTURE: u64 = 400;

/// Fixtures are a few hundred KiB at most and every walker is linear, so this
/// bound catches non-terminating loops, not a slow or instrumented host.
const PER_MUTANT: Duration = Duration::from_secs(5);

struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(bound).unwrap()).unwrap()
    }
}

/// Truncates, flips bytes, or overwrites a 4-byte window with a hostile length.
fn mutate(original: &[u8], random: &mut SplitMix64) -> Vec<u8> {
    let mut bytes = original.to_vec();
    match random.next() % 3 {
        0 => bytes.truncate(random.below(bytes.len())),
        1 => {
            for _ in 0..=random.below(3) {
                let at = random.below(bytes.len());
                bytes[at] ^= u8::try_from(random.below(255) + 1).unwrap();
            }
        }
        _ => {
            let at = random.below(bytes.len().saturating_sub(4).max(1));
            let candidates = [
                0,
                1,
                7,
                8,
                u32::MAX,
                u32::MAX / 2,
                u32::try_from(original.len()).unwrap(),
                u32::try_from(random.below(1 << 16)).unwrap(),
            ];
            let value = candidates[random.below(candidates.len())];
            let encoded = if random.next().is_multiple_of(2) {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            let end = (at + 4).min(bytes.len());
            bytes[at..end].copy_from_slice(&encoded[..end - at]);
        }
    }
    bytes
}

// guard:no-backend — pure in-process walker robustness over committed fixtures.
#[test]
fn corrupted_fixtures_reject_or_strip_to_a_fixpoint() {
    let mut random = SplitMix64(0x2247);
    for (name, original) in FIXTURES {
        let clean = strip(original, Claim::Covered)
            .expect("every fixture strips")
            .expect("every fixture is a covered format");
        assert_eq!(
            strip(&clean.bytes, Claim::Covered).as_ref(),
            Ok(&Some(clean)),
            "{name} fixpoint"
        );
        for index in 0..MUTANTS_PER_FIXTURE {
            let mutant = mutate(original, &mut random);
            let started = Instant::now();
            if let Ok(Some(output)) = strip(&mutant, Claim::Covered) {
                assert_eq!(
                    strip(&output.bytes, Claim::Covered).as_ref(),
                    Ok(&Some(output)),
                    "{name} mutant {index} does not strip to a fixpoint"
                );
            }
            assert!(
                started.elapsed() < PER_MUTANT,
                "{name} mutant {index} exceeded {PER_MUTANT:?}"
            );
        }
    }
}
