use std::hint::black_box;
use std::time::Instant;

use raydo_services::frame_hash::{fnv1a_pixels, frame_hash};

#[test]
fn frame_hash_sees_every_byte_including_tails() {
    for size in [0, 1, 2, 3, 4, 7, 8, 9, 15, 31, 32, 33, 47, 63, 64, 65, 100, 257] {
        let base: Vec<u8> = (0..size)
            .map(|i| ((i as u32 * 37 + 11) % 251) as u8)
            .collect();
        let hash = frame_hash(&base).0;
        assert_eq!(hash, frame_hash(&base).0, "size {size} is deterministic");
        for pos in 0..size {
            let mut changed = base.clone();
            changed[pos] ^= 0x01;
            assert_ne!(
                hash,
                frame_hash(&changed).0,
                "size {size} byte {pos} must change the hash"
            );
        }
    }
}

#[test]
fn frame_hash_sees_each_lane_and_swapped_lanes() {
    let base: Vec<u8> = (0..128)
        .map(|i| ((i as u32 * 73 + 19) % 251) as u8)
        .collect();
    let hash = frame_hash(&base).0;
    for lane in 0..4 {
        for byte in 0..8 {
            for block in 0..2 {
                let pos = block * 32 + lane * 8 + byte;
                let mut changed = base.clone();
                changed[pos] ^= 0x80;
                assert_ne!(
                    hash,
                    frame_hash(&changed).0,
                    "block {block} lane {lane} byte {byte} must change the hash"
                );
            }
        }
    }
    for (left, right) in [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)] {
        let mut swapped = base.clone();
        for i in 0..8 {
            swapped.swap(left * 8 + i, right * 8 + i);
        }
        assert_ne!(
            hash,
            frame_hash(&swapped).0,
            "swapping lanes {left} and {right} must change the hash"
        );
    }
}

#[test]
fn frame_hash_sees_swapped_blocks_and_pixels() {
    let base: Vec<u8> = (0..96)
        .map(|i| ((i as u32 * 29 + 7) % 251) as u8)
        .collect();
    let hash = frame_hash(&base).0;
    let mut swapped_blocks = base.clone();
    for i in 0..32 {
        swapped_blocks.swap(i, 32 + i);
    }
    assert_ne!(hash, frame_hash(&swapped_blocks).0);
    let mut swapped_pixels = base.clone();
    for i in 0..4 {
        swapped_pixels.swap(i, 4 + i);
    }
    assert_ne!(hash, frame_hash(&swapped_pixels).0);
}

/// Two patterns that collided in an earlier hand-written lane hash.
#[test]
fn frame_hash_sees_the_reported_cancelling_patterns() {
    let word = |value: u64| value.to_le_bytes();
    let mut first = vec![0u8; 64];
    first[..8].copy_from_slice(&word(0xff00_0000_ff00_0699));
    first[32..40].copy_from_slice(&word(0xff00_8000_ff00_0000));
    let mut second = first.clone();
    for (at, mask) in [(0, 0xc000_0000_0000_0000), (32, 0x8d44_8256_2a24_1292)] {
        for (byte, flip) in second[at..at + 8].iter_mut().zip(word(mask)) {
            *byte ^= flip;
        }
    }
    assert_ne!(frame_hash(&first).0, frame_hash(&second).0);
    let mut alpha = first.clone();
    for byte in [7, 35, 39] {
        alpha[byte] ^= 0x80;
    }
    assert_ne!(frame_hash(&first).0, frame_hash(&alpha).0);
}

#[test]
fn frame_hash_sees_row_padding_bytes() {
    let width = 3usize;
    let stride = 5usize;
    let height = 20usize;
    let row_bytes = stride * 4;
    let mut frame = vec![0u8; row_bytes * height];
    for y in 0..height {
        for x in 0..width {
            let at = y * row_bytes + x * 4;
            frame[at] = (x * 50 + 20) as u8;
            frame[at + 1] = (y * 11 + 3) as u8;
            frame[at + 2] = ((x + y) % 256) as u8;
            frame[at + 3] = 0xff;
        }
    }
    let hash = frame_hash(&frame).0;
    for y in 0..height {
        for x in width..stride {
            for channel in 0..4 {
                let mut changed = frame.clone();
                changed[y * row_bytes + x * 4 + channel] ^= 0x01;
                assert_ne!(
                    hash,
                    frame_hash(&changed).0,
                    "padding row {y} column {x} channel {channel} must change the hash"
                );
            }
        }
    }
}

/// Expected values from `xxhsum -H2` (XXH3-128, independent implementation).
#[test]
fn frame_hash_matches_fixed_xxh3_128_values() {
    let all_bytes: Vec<u8> = (0u8..=255).collect();
    let cases: [(&[u8], u128); 3] = [
        (b"", 0x99aa_06d3_0147_98d8_6001_c324_468d_497f),
        (b"raydo", 0xb917_b95f_2ea7_f429_4a2b_eb2b_bf00_5913),
        (&all_bytes, 0xf1f8_a93f_5084_9ac3_9408_a443_3b95_2d71),
    ];
    for (bytes, expected) in cases {
        assert_eq!(frame_hash(bytes).0, expected, "len {}", bytes.len());
    }
}

#[test]
fn frame_hash_non_zero_count_matches_fnv1a_contract() {
    let frames: [Vec<u8>; 5] = [
        Vec::new(),
        vec![0; 4],
        vec![0, 0, 0, 0, 255, 0, 0, 255],
        vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0],
        vec![0; 33],
    ];
    for frame in &frames {
        assert_eq!(frame_hash(frame).1, fnv1a_pixels(frame).1);
    }
    assert_eq!(fnv1a_pixels(&[1, 2, 3, 4]).0, 0xbe7a_5e77_5165_785d);
    assert_eq!(
        fnv1a_pixels(&[0, 0, 0, 0, 255, 0, 0, 255]).0,
        0xcdab_af8b_04c5_82a3
    );
}

#[test]
fn frame_hash_same_bytes_same_value_and_one_byte_differs() {
    let frame = vec![0x5au8; 96];
    assert_eq!(frame_hash(&frame), frame_hash(&frame));
    let mut changed = frame.clone();
    changed[0] = 0x5b;
    assert_ne!(frame_hash(&frame).0, frame_hash(&changed).0);
    let blank = vec![0u8; 4096];
    assert_eq!(frame_hash(&blank).1, 0);
    let mut pixel = blank.clone();
    pixel[2048] = 1;
    assert_eq!(frame_hash(&pixel).1, 1);
    assert_ne!(frame_hash(&blank).0, frame_hash(&pixel).0);
}

fn median(samples: &mut [f64]) -> f64 {
    samples.sort_by(|a, b| a.total_cmp(b));
    let mid = samples.len() / 2;
    if samples.len() % 2 == 0 {
        (samples[mid - 1] + samples[mid]) / 2.0
    } else {
        samples[mid]
    }
}

#[test]
#[ignore = "benchmark: prints old and new frame hash time"]
fn bench_frame_hash_1080x2400() {
    const WIDTH: usize = 1080;
    const HEIGHT: usize = 2400;
    let mut state = 0x243f_6a88_85a3_08d3u64;
    let pixels: Vec<u8> = (0..WIDTH * HEIGHT * 4)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect();
    let old = fnv1a_pixels(&pixels);
    let new = frame_hash(&pixels);
    assert_eq!(old.1, new.1);
    for _ in 0..3 {
        black_box(fnv1a_pixels(black_box(&pixels)));
        black_box(frame_hash(black_box(&pixels)));
    }
    let runs = 200;
    let mut old_ms = Vec::with_capacity(runs);
    let mut new_ms = Vec::with_capacity(runs);
    for _ in 0..runs {
        let started = Instant::now();
        let value = fnv1a_pixels(black_box(&pixels));
        old_ms.push(started.elapsed().as_secs_f64() * 1e3);
        black_box(value);
        let started = Instant::now();
        let value = frame_hash(black_box(&pixels));
        new_ms.push(started.elapsed().as_secs_f64() * 1e3);
        black_box(value);
    }
    println!(
        "1080x2400 RGBA {} bytes: old fnv1a_pixels median {:.3} ms, new frame_hash median {:.3} ms, speedup {:.1}x",
        pixels.len(),
        median(&mut old_ms),
        median(&mut new_ms),
        median(&mut old_ms) / median(&mut new_ms)
    );
}
