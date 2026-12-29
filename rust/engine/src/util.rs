//! util.c: little-endian helpers, bitsets, text, checksums, sorting.

use std::cmp::Reverse;
use std::ops::{Index, IndexMut};
use std::sync::Arc;
use std::time::Instant;

// ------------------------------------------------------------------
// Little-endian helpers (xfdefrag.h). `p` starts at the value.
// ------------------------------------------------------------------

/// 16-bit little-endian value at the start of `p`.
pub fn rd16(p: &[u8]) -> u16 {
    u16::from_le_bytes([p[0], p[1]])
}

/// 32-bit little-endian value at the start of `p`.
pub fn rd32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}

/// 64-bit little-endian value at the start of `p`.
pub fn rd64(p: &[u8]) -> u64 {
    u64::from(rd32(p)) | u64::from(rd32(&p[4..])) << 32
}

/// Store `v` little-endian at the start of `p`.
pub fn wr16(p: &mut [u8], v: u16) {
    p[..2].copy_from_slice(&v.to_le_bytes());
}

/// Store `v` little-endian at the start of `p`.
pub fn wr32(p: &mut [u8], v: u32) {
    p[..4].copy_from_slice(&v.to_le_bytes());
}

/// Store `v` little-endian at the start of `p`.
pub fn wr64(p: &mut [u8], v: u64) {
    p[..8].copy_from_slice(&v.to_le_bytes());
}

// ------------------------------------------------------------------
// Bitsets (xfdefrag.h): bit i of a Vec<u64>.
// ------------------------------------------------------------------

/// Bit `i` of the bitset `b`.
pub fn bit_get(b: &[u64], i: u64) -> bool {
    (b[(i >> 6) as usize] >> (i & 63)) & 1 != 0
}

/// Set bit `i` of the bitset `b`.
pub fn bit_set(b: &mut [u64], i: u64) {
    b[(i >> 6) as usize] |= 1u64 << (i & 63);
}

/// Clear bit `i` of the bitset `b`.
pub fn bit_clr(b: &mut [u64], i: u64) {
    b[(i >> 6) as usize] &= !(1u64 << (i & 63));
}

// ------------------------------------------------------------------
// Owner of each cluster
// ------------------------------------------------------------------

const BLOCK: usize = 1024;

#[derive(Debug, Clone)]
enum Block {
    /// every cluster of the block has the same owner
    One(u32),
    Each(Arc<[u32; BLOCK]>),
}

/// The owner of each cluster. An NTFS drive of 4 TB has a thousand million
/// clusters of 4 KiB, so a block with a single owner takes no memory of its
/// own, and a clone shares the others until one of the two changes them.
#[derive(Debug, Clone, Default)]
pub struct Owners {
    n: usize,
    b: Vec<Block>,
}

impl Owners {
    /// `n` clusters, all of `owner`.
    pub fn new(n: usize, owner: u32) -> Owners {
        Owners {
            n,
            b: vec![Block::One(owner); n.div_ceil(BLOCK)],
        }
    }

    /// Clusters [at, at+len) are of `owner` from now on.
    pub fn fill(&mut self, at: usize, len: usize, owner: u32) {
        assert!(at + len <= self.n);
        let mut i = at;
        while i < at + len {
            let k = i / BLOCK;
            let end = ((k + 1) * BLOCK).min(at + len);
            if i.is_multiple_of(BLOCK) && (end - i == BLOCK || end == self.n) {
                self.b[k] = Block::One(owner);
            } else {
                self.each(k)[i % BLOCK..][..end - i].fill(owner);
            }
            i = end;
        }
    }

    fn each(&mut self, k: usize) -> &mut [u32; BLOCK] {
        if let Block::One(o) = self.b[k] {
            self.b[k] = Block::Each(Arc::new([o; BLOCK]));
        }
        match &mut self.b[k] {
            Block::Each(e) => Arc::make_mut(e),
            Block::One(_) => unreachable!(),
        }
    }
}

impl Index<usize> for Owners {
    type Output = u32;
    fn index(&self, i: usize) -> &u32 {
        assert!(i < self.n);
        match &self.b[i / BLOCK] {
            Block::One(o) => o,
            Block::Each(e) => &e[i % BLOCK],
        }
    }
}

impl IndexMut<usize> for Owners {
    fn index_mut(&mut self, i: usize) -> &mut u32 {
        assert!(i < self.n);
        &mut self.each(i / BLOCK)[i % BLOCK]
    }
}

// ------------------------------------------------------------------
// Aligned buffers (xmalloc_aligned)
// ------------------------------------------------------------------

/// A zeroed byte buffer whose start is aligned to 4096 bytes, as
/// `xmalloc_aligned` gave (raw devices on macOS read into it). Safe: it is a
/// window into a larger `Vec<u8>`.
#[derive(Debug, Default)]
pub struct AlignedBuf {
    v: Vec<u8>,
    off: usize,
    len: usize,
}

impl AlignedBuf {
    /// `n` zero bytes, page aligned.
    pub fn new(n: usize) -> AlignedBuf {
        let v = vec![0u8; n + 4095];
        let off = v.as_ptr().align_offset(4096);
        AlignedBuf { v, off, len: n }
    }

    /// The bytes.
    pub fn as_slice(&self) -> &[u8] {
        &self.v[self.off..self.off + self.len]
    }

    /// The bytes, writable.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.v[self.off..self.off + self.len]
    }
}

// ------------------------------------------------------------------
// Text
// ------------------------------------------------------------------

/// `strerror(e)`: the C library's text for errno `e` (what C messages show).
pub fn strerror(e: i32) -> String {
    // std formats it as "<strerror text> (os error N)" with the C library's text
    let s = std::io::Error::from_raw_os_error(e).to_string();
    let tail = format!(" (os error {e})");
    match s.strip_suffix(&tail) {
        Some(t) => t.to_string(),
        None => s,
    }
}

/// `human_size`: "512 B", "1.00 MiB", "37.5 GiB" ("1.00 MiB" rather than
/// "1024 KiB").
pub fn human_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut x = b as f64;
    let mut i = 0;
    while x >= 999.5 && i < 4 {
        x /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        let prec = if x < 10.0 {
            2
        } else if x < 100.0 {
            1
        } else {
            0
        };
        // like printf's %.*f: the exact binary value, rounded half to even
        format!("{x:.prec$} {}", U[i])
    }
}

/// `sanitize_display`: C0/C1 control characters and DEL become '?' so that
/// untrusted names cannot inject terminal escapes. Every replacement is
/// ASCII for a whole character, so the text stays valid UTF-8.
pub fn sanitize_display(s: &mut String) {
    let mut b = std::mem::take(s).into_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] < 0x20 || b[i] == 0x7F {
            b[i] = b'?';
        } else if b[i] == 0xC2 && i + 1 < b.len() && (0x80..=0x9F).contains(&b[i + 1]) {
            b[i] = b'?'; // U+0080..U+009F (C1 controls, e.g. CSI)
            b[i + 1] = b'?';
            i += 1;
        }
        i += 1;
    }
    // INFALLIBLE: only whole characters were replaced by ASCII
    *s = String::from_utf8(b).unwrap_or_default();
}

/// The text before the first NUL: what C sees of a string that holds one
/// (`utf16_to_utf8` writes NULs that are in the UTF-16 name).
pub fn until_nul(s: &str) -> &str {
    &s[..s.find('\0').unwrap_or(s.len())]
}

/// `utf16_to_utf8`: UTF-16 to UTF-8, lone surrogates as U+FFFD, stopping
/// before a character that would not fit in `outsz` bytes with a NUL after
/// it (as the C buffer of `outsz` bytes). Returns what C wrote: every byte,
/// NULs included (see `until_nul`).
pub fn utf16_to_utf8(input: &[u16], outsz: usize) -> String {
    let mut out = String::new();
    for ch in char::decode_utf16(input.iter().copied()) {
        let ch = ch.unwrap_or(char::REPLACEMENT_CHARACTER);
        if out.len() + ch.len_utf8() + 1 > outsz {
            break;
        }
        out.push(ch);
    }
    out
}

/// Marks an invalid byte in `utf8_decode`'s result (never a code point).
pub const UTF8_INVALID: u32 = 0x8000_0000;

/// `utf8_decode`: the next code point of `s` at `*p` (before `s.len()`),
/// advancing `*p`. An invalid byte (overlong forms, surrogates, past
/// U+10FFFF, truncated) stands for itself with `UTF8_INVALID` set, and `*p`
/// advances by one.
pub fn utf8_decode(s: &[u8], p: &mut usize) -> u32 {
    const MIN: [u32; 4] = [0, 0x80, 0x800, 0x10000];
    let c = u32::from(s[*p]);
    let start = *p + 1;
    if c < 0x80 {
        *p = start;
        return c;
    }
    let more: usize = match c {
        0xF8.. => 0,
        0xF0.. => 3,
        0xE0.. => 2,
        0xC0.. => 1,
        _ => 0,
    };
    if more != 0 && s.len() - start >= more {
        let mut u = c & (0x3Fu32 >> more);
        let mut k = 0;
        while k < more && (s[start + k] & 0xC0) == 0x80 {
            u = u << 6 | u32::from(s[start + k] & 0x3F);
            k += 1;
        }
        if k == more && u >= MIN[more] && u <= 0x10FFFF && !(0xD800..=0xDFFF).contains(&u) {
            *p = start + more;
            return u;
        }
    }
    *p = start;
    c | UTF8_INVALID
}

/// `utf8_to_utf16`: the UTF-16 of `s` (up to its first NUL, as C reads
/// it); empty if longer than `outmax` units (C returns 0).
pub fn utf8_to_utf16(s: &str, outmax: usize) -> Vec<u16> {
    let out: Vec<u16> = until_nul(s).encode_utf16().collect();
    if out.len() > outmax {
        Vec::new()
    } else {
        out
    }
}

// ------------------------------------------------------------------
// Checksums
// ------------------------------------------------------------------

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static CRC_TABLE: [u32; 256] = crc_table();

/// `crc32_update`: CRC-32 (IEEE, as zlib) of `buf`, continuing from `crc`
/// (0 to start).
pub fn crc32_update(crc: u32, buf: &[u8]) -> u32 {
    let mut crc = !crc;
    for &b in buf {
        crc = CRC_TABLE[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

/// `hash64`: fast non-cryptographic 64-bit hash used to compare copied data.
/// Reads 8-byte words in the machine's order, as C's memcpy did.
pub fn hash64(buf: &[u8], mut h: u64) -> u64 {
    const M: u64 = 0x9E37_79B9_7F4A_7C15;
    h ^= (buf.len() as u64).wrapping_mul(M);
    let (words, rest) = buf.as_chunks::<8>();
    for w in words {
        let k = u64::from_ne_bytes(*w);
        h = (h ^ k.wrapping_mul(M)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 31;
    }
    for &b in rest {
        h = (h ^ u64::from(b)).wrapping_mul(0x94D0_49BB_1331_11EB);
    }
    h ^= h >> 29;
    h
}

// ------------------------------------------------------------------
// Sorting and time
// ------------------------------------------------------------------

/// `sortkey_t`: node index `idx` and the two keys `sort_keys` orders by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SortKey {
    pub k1: u64,
    pub k2: u64,
    pub idx: u32,
}

/// `sort_keys`: by `k1` descending, then `k2` descending, then `idx`
/// ascending. The order is total, so qsort's instability changes nothing.
pub fn sort_keys(k: &mut [SortKey]) {
    k.sort_unstable_by_key(|x| (Reverse(x.k1), Reverse(x.k2), x.idx));
}

/// `now_seconds`: seconds on a monotonic clock (only differences matter).
pub fn now_seconds() -> f64 {
    thread_local! {
        static T0: Instant = Instant::now();
    }
    T0.with(|t0| t0.elapsed().as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn le_helpers_round_trip() {
        let mut b = [0u8; 8];
        wr64(&mut b, 0x0102_0304_0506_0708);
        assert_eq!(b, [8, 7, 6, 5, 4, 3, 2, 1]); // little-endian on disk, any host
        assert_eq!(rd64(&b), 0x0102_0304_0506_0708);
        assert_eq!(rd32(&b[4..]), 0x0102_0304);
        assert_eq!(rd16(&b[6..]), 0x0102);
        wr16(&mut b, 0xBEEF);
        wr32(&mut b[2..], 0xDEAD_C0DE);
        assert_eq!(rd16(&b), 0xBEEF);
        assert_eq!(rd32(&b[2..]), 0xDEAD_C0DE);
    }

    #[test]
    fn bitset_bits_are_independent() {
        let mut b = vec![0u64; 2];
        bit_set(&mut b, 0);
        bit_set(&mut b, 63);
        bit_set(&mut b, 64);
        assert!(bit_get(&b, 0) && bit_get(&b, 63) && bit_get(&b, 64));
        assert!(!bit_get(&b, 1) && !bit_get(&b, 127));
        bit_clr(&mut b, 63);
        assert_eq!(b, vec![1, 1]);
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        // the CRC-32 check value of "123456789" (zlib, the journal format)
        assert_eq!(crc32_update(0, b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_update(0, b""), 0);
        // continuing a CRC equals one pass: the journal sums records piecewise
        let one = crc32_update(0, b"hello world");
        let two = crc32_update(crc32_update(0, b"hello "), b"world");
        assert_eq!(one, two);
    }

    #[test]
    fn hash64_matches_c() {
        // the C hash64 (util.c) on x86_64 gives these; read-back compares
        // what was written with what is read, so the function must be exact
        assert_eq!(hash64(b"abcdefgh12345", 0), 11600086027748108);
        assert_eq!(hash64(b"", 0), 0);
        assert_ne!(hash64(b"abcdefgh12346", 0), hash64(b"abcdefgh12345", 0));
    }

    /// v1.3's human_size (util.c) with the C library's snprintf: Rust's
    /// `{:.N}` must round as printf's `%.*f` does.
    fn c_human_size(b: u64) -> String {
        const U: [&std::ffi::CStr; 5] = [c"B", c"KiB", c"MiB", c"GiB", c"TiB"];
        let mut x = b as f64;
        let mut i = 0;
        while x >= 999.5 && i < 4 {
            x /= 1024.0;
            i += 1;
        }
        if i == 0 {
            return format!("{b} B");
        }
        let prec: libc::c_int = if x < 10.0 {
            2
        } else if x < 100.0 {
            1
        } else {
            0
        };
        let mut buf = [0u8; 32];
        // SAFETY: snprintf writes at most 32 bytes, NUL included, into buf;
        // the format takes an int, a double and a C string, as passed.
        unsafe {
            libc::snprintf(
                buf.as_mut_ptr().cast(),
                buf.len(),
                c"%.*f %s".as_ptr(),
                prec,
                x,
                U[i].as_ptr(),
            )
        };
        until_nul(std::str::from_utf8(&buf).unwrap_or("")).to_string()
    }

    #[test]
    fn human_size_equals_c_printf() {
        let mut s: u64 = 1;
        for _ in 0..200_000 {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let v = s >> (s % 64);
            assert_eq!(human_size(v), c_human_size(v), "{v}");
        }
        for v in 0..3_000_000u64 {
            assert_eq!(human_size(v), c_human_size(v), "{v}");
        }
    }

    #[test]
    fn utf16_to_utf8_handles_surrogates_and_limits() {
        // pair -> one 4-byte character
        assert_eq!(utf16_to_utf8(&[0xD83D, 0xDE00], 64), "\u{1F600}");
        // lone high, lone low, reversed pair -> U+FFFD each
        assert_eq!(utf16_to_utf8(&[0xD800, 0x41], 64), "\u{FFFD}A");
        assert_eq!(utf16_to_utf8(&[0xDC00], 64), "\u{FFFD}");
        assert_eq!(utf16_to_utf8(&[0xDC00, 0xD800], 64), "\u{FFFD}\u{FFFD}");
        // a lone high before a pair: the pair still decodes
        assert_eq!(
            utf16_to_utf8(&[0xD800, 0xD83D, 0xDE00], 64),
            "\u{FFFD}\u{1F600}"
        );
        // high surrogate at the end
        assert_eq!(utf16_to_utf8(&[0x41, 0xD800], 64), "A\u{FFFD}");
        // stops before a character that does not fit with its NUL
        assert_eq!(utf16_to_utf8(&[0x41, 0xE9], 3), "A");
        assert_eq!(utf16_to_utf8(&[0x41, 0xE9], 4), "A\u{E9}");
        assert_eq!(utf16_to_utf8(&[0x41], 0), "");
        // a NUL is copied; C would end the string there
        let s = utf16_to_utf8(&[0x41, 0, 0x42], 64);
        assert_eq!(s.len(), 3);
        assert_eq!(until_nul(&s), "A");
    }

    #[test]
    fn utf8_decode_rejects_what_must_never_match() {
        let dec = |b: &[u8]| {
            let mut p = 0;
            let c = utf8_decode(b, &mut p);
            (c, p)
        };
        assert_eq!(dec(b"A"), (0x41, 1));
        assert_eq!(dec("é".as_bytes()), (0xE9, 2));
        assert_eq!(dec("\u{10FFFF}".as_bytes()), (0x10FFFF, 4));
        // overlong "A" (C1 81) must not decode to 'A'
        assert_eq!(dec(&[0xC1, 0x81]), (0xC1 | UTF8_INVALID, 1));
        // overlong 3-byte NUL, surrogate, past U+10FFFF, 0xF8+
        assert_eq!(dec(&[0xE0, 0x80, 0x80]), (0xE0 | UTF8_INVALID, 1));
        assert_eq!(dec(&[0xED, 0xA0, 0x80]), (0xED | UTF8_INVALID, 1));
        assert_eq!(dec(&[0xF4, 0x90, 0x80, 0x80]), (0xF4 | UTF8_INVALID, 1));
        assert_eq!(
            dec(&[0xF8, 0x88, 0x80, 0x80, 0x80]),
            (0xF8 | UTF8_INVALID, 1)
        );
        // truncated sequence and lone continuation byte
        assert_eq!(dec(&[0xE2, 0x82]), (0xE2 | UTF8_INVALID, 1));
        assert_eq!(dec(&[0x80]), (0x80 | UTF8_INVALID, 1));
    }

    #[test]
    fn utf8_to_utf16_limits_and_pairs() {
        assert_eq!(utf8_to_utf16("Aé", 10), vec![0x41, 0xE9]);
        assert_eq!(utf8_to_utf16("\u{1F600}", 10), vec![0xD83D, 0xDE00]);
        // a pair that does not fit is an error, not half a pair
        assert!(utf8_to_utf16("\u{1F600}", 1).is_empty());
        assert!(utf8_to_utf16("AB", 1).is_empty());
        // C stops at a NUL
        assert_eq!(utf8_to_utf16("A\0B", 10), vec![0x41]);
        // round trip of a name with every width
        let name = "a\u{E9}\u{20AC}\u{1F600}";
        let u = utf8_to_utf16(name, 600);
        assert_eq!(utf16_to_utf8(&u, 2048), name);
    }

    #[test]
    fn sanitize_display_neutralises_escapes() {
        let mut s = String::from("a\x1b[2Jb\x7f\u{9b}c\u{a0}");
        sanitize_display(&mut s);
        // ESC, DEL and the C1 CSI become '?'; U+00A0 is not a control
        assert_eq!(s, "a?[2Jb???c\u{a0}");
    }

    #[test]
    fn human_size_matches_c_printf() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(999), "999 B");
        // 999.5 and up switch unit, so 1000 B shows as 0.98 KiB
        assert_eq!(human_size(1000), "0.98 KiB");
        assert_eq!(human_size(1024), "1.00 KiB");
        assert_eq!(human_size(1024 * 1024), "1.00 MiB");
        assert_eq!(human_size(10 * 1024 * 1024), "10.0 MiB");
        assert_eq!(human_size(150 * 1024 * 1024), "150 MiB");
        // ties round half to even like glibc: 1.125 KiB = 1152 B -> "1.12"
        assert_eq!(human_size(1152), "1.12 KiB");
        assert_eq!(human_size(u64::MAX), "16777216 TiB");
    }

    #[test]
    fn sort_keys_orders_by_size_then_pieces_then_index() {
        let mut k = vec![
            SortKey {
                k1: 1,
                k2: 5,
                idx: 3,
            },
            SortKey {
                k1: 2,
                k2: 1,
                idx: 9,
            },
            SortKey {
                k1: 1,
                k2: 5,
                idx: 1,
            },
            SortKey {
                k1: 1,
                k2: 7,
                idx: 2,
            },
        ];
        sort_keys(&mut k);
        let idx: Vec<u32> = k.iter().map(|x| x.idx).collect();
        assert_eq!(idx, vec![9, 2, 1, 3]);
    }

    #[test]
    fn strerror_is_the_c_text() {
        assert_eq!(strerror(libc::ENOENT), "No such file or directory");
        assert_eq!(strerror(libc::EIO), "Input/output error");
    }

    #[test]
    fn aligned_buf_is_page_aligned_and_zeroed() {
        let mut b = AlignedBuf::new(5000);
        assert_eq!(b.as_slice().as_ptr() as usize % 4096, 0);
        assert_eq!(b.as_slice().len(), 5000);
        assert!(b.as_slice().iter().all(|&x| x == 0));
        b.as_mut_slice()[4999] = 1;
        assert_eq!(b.as_slice()[4999], 1);
    }
}
