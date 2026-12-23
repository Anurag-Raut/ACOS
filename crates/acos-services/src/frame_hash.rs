//! Frame pixel hashes.
//!
//! `fnv1a_pixels` is the published `pixels_fnv1a` contract (FNV-1a 64 over the
//! RGBA bytes) plus the non-zero pixel count. `frame_hash` is the fast
//! in-process identity used for change comparisons; it is never serialized.

/// FNV-1a 64 over every four-byte pixel plus the count of pixels with a
/// non-zero byte. The value and count are the published C1 evidence fields.
pub fn fnv1a_pixels(pixels: &[u8]) -> (u64, usize) {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut non_zero = 0usize;
    for px in pixels.chunks_exact(4) {
        for b in px {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        if px.iter().any(|b| *b != 0) {
            non_zero += 1;
        }
    }
    (hash, non_zero)
}

/// One lane step. It is a bijection of `lane ^ word`, so a changed word always
/// changes the lane, and two multiplications with a fold after each spread the
/// change over all bits, so a fixed change in the next words cannot cancel it.
#[inline(always)]
fn step(lane: u64, word: u64) -> u64 {
    let mut x = (lane ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 32;
    x = x.wrapping_mul(0xd6e8_feb8_6659_fd93);
    x ^ (x >> 29)
}

fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Fast in-process pixel identity hash and the exact non-zero pixel count.
/// Every byte, including row padding and a partial final block, changes the
/// result. The value is only for equality comparisons inside one process.
pub fn frame_hash(pixels: &[u8]) -> (u64, usize) {
    let mut lanes = [1u64, 2, 3, 4];
    let mut non_zero = 0usize;
    let mut blocks = pixels.chunks_exact(32);
    for block in &mut blocks {
        for (lane, word) in lanes.iter_mut().zip(block.chunks_exact(8)) {
            let word = u64::from_le_bytes(word.try_into().unwrap());
            non_zero += usize::from(word as u32 != 0) + usize::from((word >> 32) as u32 != 0);
            *lane = step(*lane, word);
        }
    }
    let remainder = blocks.remainder();
    for pixel in remainder.chunks_exact(4) {
        if u32::from_le_bytes(pixel.try_into().unwrap()) != 0 {
            non_zero += 1;
        }
    }
    let [mut a, b, c, d] = lanes;
    for chunk in remainder.chunks(8) {
        let mut bytes = [0u8; 8];
        bytes[..chunk.len()].copy_from_slice(chunk);
        a = step(a, u64::from_le_bytes(bytes));
    }
    let mut hash = mix64(a);
    hash = mix64(hash ^ b);
    hash = mix64(hash ^ c);
    hash = mix64(hash ^ d);
    hash = mix64(hash ^ (pixels.len() as u64));
    (hash, non_zero)
}
