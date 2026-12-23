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

/// Fast in-process pixel identity (XXH3-128 over every byte, row padding
/// included) and the non-zero pixel count. Only for equality comparisons inside
/// one process.
pub fn frame_hash(pixels: &[u8]) -> (u128, usize) {
    let non_zero = pixels
        .chunks_exact(4)
        .filter(|px| u32::from_ne_bytes([px[0], px[1], px[2], px[3]]) != 0)
        .count();
    (xxhash_rust::xxh3::xxh3_128(pixels), non_zero)
}
