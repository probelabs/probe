//! Shared by build.rs and the two token counters. All integers are little
//! endian, including when the build host and target differ. The directory
//! has one extra offset so even the last bucket is a bounded slice.
pub(crate) const BUCKETS: usize = 1 << 16;

// Initial merge candidates are always adjacent bytes. Address ASCII
// pairs directly, including misses, without hashing or walking a bucket.
pub(crate) const PAIRS: usize = 128 * 128;

#[inline]
pub(crate) fn ascii_pair(key: &[u8]) -> Option<usize> {
    match key {
        &[a, b] if (a | b) < 128 => Some(usize::from(a) * 128 + usize::from(b)),
        _ => None,
    }
}

#[inline]
pub(crate) fn bucket(key: &[u8]) -> usize {
    let mut h = 2166136261u32;
    for &byte in key {
        h = (h ^ u32::from(byte)).wrapping_mul(16777619);
    }
    (h ^ (h >> 16)) as usize & (BUCKETS - 1)
}

fn word(data: &[u8]) -> usize {
    u32::from_le_bytes(data[..4].try_into().unwrap()) as usize
}

#[inline]
pub(crate) fn lookup(index: &[u8], key: &[u8]) -> Option<u32> {
    if key.len() > u8::MAX as usize {
        return None;
    }
    if let Some(i) = ascii_pair(key) {
        let rank = word(&index[i * 4..]) as u32;
        return (rank != u32::MAX).then_some(rank);
    }
    let offset = &index[(PAIRS + bucket(key)) * 4..];
    let mut entries = &index[word(offset)..word(&offset[4..])];
    while !entries.is_empty() {
        let header = word(entries);
        let (bytes, rest) = entries[4..].split_at(header & 255);
        if bytes == key {
            return Some((header >> 8) as u32);
        }
        entries = rest;
    }
    None
}
