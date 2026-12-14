//! SSE2 fast paths for byte scans. SSE2 is part of the x86_64 baseline, so no runtime check is needed. Each block comes
//! from a `&[u8; 16]`, so a load cannot read past its slice. Other targets use the scalar code only.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
use std::arch::x86_64::*;

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline(always)]
fn load(block: &[u8; 16]) -> __m128i {
    // SAFETY: `block` is 16 readable bytes, and `loadu` needs no alignment.
    unsafe { _mm_loadu_si128(block.as_ptr().cast()) }
}

/// The 16 bytes of `bytes` from `at`, or `None` when fewer are left.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline(always)]
fn block(bytes: &[u8], at: usize) -> Option<&[u8; 16]> {
    bytes.get(at..at.checked_add(16)?)?.first_chunk()
}

/// A bit for each byte of `block` that is equal to `byte`, with bit 0 for the first one.
#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
#[inline(always)]
fn eq_bits(block: &[u8; 16], byte: u8) -> u32 {
    // SAFETY: these intrinsics need only SSE2, which the `cfg` makes sure of.
    unsafe { _mm_movemask_epi8(_mm_cmpeq_epi8(load(block), _mm_set1_epi8(byte as i8))) as u32 }
}

/// The length of the printable ASCII text (`0x20..=0x7e`) at the start of `bytes`.
#[inline(never)]
pub fn printable(bytes: &[u8]) -> usize {
    let mut at = 0;
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    for block in bytes.as_chunks().0 {
        // `0x20..=0x7e` plus 0x60 is `-128..=-34` as signed bytes, and each other byte is above that.
        // SAFETY: these intrinsics need only SSE2, which the `cfg` makes sure of.
        let other = unsafe {
            let moved = _mm_add_epi8(load(block), _mm_set1_epi8(0x60));
            _mm_movemask_epi8(_mm_cmpgt_epi8(moved, _mm_set1_epi8(-34)))
        };
        if other != 0 {
            return at + other.trailing_zeros() as usize;
        }
        at += 16;
    }
    while bytes.get(at).is_some_and(|b| (0x20..=0x7e).contains(b)) {
        at += 1;
    }
    at
}

/// The longest needle of the SSE2 search. At worst each place of the text is compared with the whole needle, so a limit
/// on the needle keeps the time linear in the text.
const SHORT: usize = 32;

/// The position of the first occurrence of a byte.
#[inline]
pub fn find_byte(hay: &[u8], byte: u8) -> Option<usize> {
    if hay.is_empty() {
        return None;
    }
    // SAFETY: `hay` is valid for `hay.len()` bytes; `memchr` returns null or a pointer within `hay`.
    let p = unsafe { libc::memchr(hay.as_ptr().cast(), libc::c_int::from(byte), hay.len()) };
    (!p.is_null()).then(|| p as usize - hay.as_ptr() as usize)
}

/// The first occurrence of `byte` ignoring ASCII case, including in non-UTF-8 input.
#[inline(never)]
pub fn find_ascii_case(bytes: &[u8], byte: u8) -> Option<usize> {
    if !byte.is_ascii_alphabetic() {
        return find_byte(bytes, byte);
    }
    // Setting bit 5 maps exactly the two cases of this ASCII letter to lowercase.
    let lower = byte.to_ascii_lowercase();
    if bytes.first().is_some_and(|b| b | 0x20 == lower) {
        return Some(0);
    }
    let mut at = 0;
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    for block in bytes.as_chunks().0 {
        let hits = eq_bits(block, lower) | eq_bits(block, byte.to_ascii_uppercase());
        if hits != 0 {
            return Some(at + hits.trailing_zeros() as usize);
        }
        at += 16;
    }
    while let Some(&b) = bytes.get(at) {
        if b | 0x20 == lower {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// The first byte matching any of the three delimiters.
#[cfg(feature = "extras")]
#[inline]
pub fn find_any3(bytes: &[u8], [a, b, c]: [u8; 3]) -> Option<usize> {
    let mut at = 0;
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    for block in bytes.as_chunks().0 {
        let hits = eq_bits(block, a) | eq_bits(block, b) | eq_bits(block, c);
        if hits != 0 {
            return Some(at + hits.trailing_zeros() as usize);
        }
        at += 16;
    }
    while let Some(&x) = bytes.get(at) {
        if x == a || x == b || x == c {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// The first place of `needle` in `hay`, as `str::find`. One UTF-8 text is in another only at a character boundary, so
/// the search of the bytes is exact.
#[inline(never)]
pub fn find(hay: &str, needle: &str) -> Option<usize> {
    find_bytes(hay.as_bytes(), needle.as_bytes())
}

/// The first place of `needle` in `hay`.
#[inline(never)]
pub fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let (Some(&first), Some(&last)) = (needle.first(), needle.last()) else { return Some(0) };
    let end = hay.len().checked_sub(needle.len())?;
    if needle.len() > SHORT {
        // SAFETY: `hay` and `needle` are valid byte slices; `memmem` returns null or a pointer inside `hay`.
        let p = unsafe { libc::memmem(hay.as_ptr().cast(), hay.len(), needle.as_ptr().cast(), needle.len()) };
        return (!p.is_null()).then(|| p as usize - hay.as_ptr() as usize);
    }
    let gap = needle.len() - 1;
    let is = |i: usize| hay.get(i..i + needle.len()) == Some(needle);
    let mut at = 0;
    // A place is a candidate when the first and the last byte of `needle` are there.
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    while let (Some(heads), Some(tails)) = (block(hay, at), block(hay, at + gap)) {
        let mut bits = eq_bits(heads, first) & eq_bits(tails, last);
        while bits != 0 {
            let i = at + bits.trailing_zeros() as usize;
            if is(i) {
                return Some(i);
            }
            bits &= bits - 1;
        }
        if at + 15 == end {
            return None;
        }
        // The last block ends at the last place. The places that it reads again are no match.
        at = (at + 16).min(end - 15);
    }
    while at <= end {
        if hay.get(at) == Some(&first) && hay.get(at + gap) == Some(&last) && is(at) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// The number of `\n` bytes in `bytes`.
#[inline(never)]
pub fn newlines(bytes: &[u8]) -> usize {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    let (bytes, mut n) = {
        let (blocks, rest) = bytes.as_chunks::<16>();
        let mut n = 0;
        // Each lane counts at most 255 blocks, so it cannot overflow.
        for group in blocks.chunks(255) {
            // SAFETY: these intrinsics need only SSE2, which the `cfg` makes sure of.
            n += unsafe {
                let zero = _mm_setzero_si128();
                let mut lanes = zero;
                for block in group {
                    lanes = _mm_sub_epi8(lanes, _mm_cmpeq_epi8(load(block), _mm_set1_epi8(b'\n' as i8)));
                }
                let sums = _mm_sad_epu8(lanes, zero);
                (_mm_cvtsi128_si64(sums) + _mm_cvtsi128_si64(_mm_unpackhi_epi64(sums, sums))) as usize
            };
        }
        (rest, n)
    };
    #[cfg(not(all(target_arch = "x86_64", target_feature = "sse2")))]
    let mut n = 0;
    for &b in bytes {
        n += usize::from(b == b'\n');
    }
    n
}

/// The place of the last space in `bytes`, as `rposition`. Blocks of 16 bytes from the end come first.
#[inline(never)]
pub fn last_space(bytes: &[u8]) -> Option<usize> {
    #[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
    let bytes = {
        let (head, blocks) = bytes.as_rchunks::<16>();
        for (k, block) in blocks.iter().enumerate().rev() {
            let spaces = eq_bits(block, b' ');
            if spaces != 0 {
                return Some(head.len() + k * 16 + (31 - spaces.leading_zeros()) as usize);
            }
        }
        head
    };
    bytes.iter().rposition(|&b| b == b' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_byte_matches_the_first_position() {
        let bytes: Vec<_> = (0..=255u8).cycle().take(512).collect();
        for start in 0..32 {
            for len in 0..=257 {
                let s = &bytes[start..start + len];
                for target in 0..=255u8 {
                    assert_eq!(find_byte(s, target), s.iter().position(|&b| b == target));
                    assert_eq!(find_ascii_case(s, target), s.iter().position(|b| b.eq_ignore_ascii_case(&target)));
                }
            }
        }
    }

    #[cfg(feature = "extras")]
    #[test]
    fn three_delimiters_find_the_first_match_at_every_block_edge() {
        let bytes: Vec<_> = (0..=255u8).cycle().take(512).collect();
        for start in 0..32 {
            for len in 0..=65 {
                let s = &bytes[start..start + len];
                for value in 0..=255u8 {
                    let targets = [value, value.wrapping_add(17), value.wrapping_sub(33)];
                    assert_eq!(find_any3(s, targets), s.iter().position(|b| targets.contains(b)));
                }
            }
        }
    }

    #[test]
    fn last_space_is_the_scalar_scan() {
        for len in 0..=279usize {
            let mut text = vec![b'x'; len];
            let check = |b: &[u8]| assert_eq!(last_space(b), b.iter().rposition(|&c| c == b' '), "len {len}");
            aligned(&text, check);
            for at in 0..len {
                text[at] = b' ';
                aligned(&text, check);
                text[at] = b'x';
            }
            for at in (0..len).rev().step_by(7) {
                text[at] = b' ';
                aligned(&text, check);
            }
        }
    }

    /// Runs `check` on `bytes` at 16 alignments, each time at the end of its own heap block.
    fn aligned(bytes: &[u8], mut check: impl FnMut(&[u8])) {
        for pad in 0..16 {
            let mut block = vec![b'\n'; pad];
            block.extend_from_slice(bytes);
            check(&block.into_boxed_slice()[pad..]);
        }
    }

    #[test]
    fn printable_is_the_scalar_scan() {
        let scalar = |b: &[u8]| b.iter().position(|b| !(0x20..=0x7e).contains(b)).unwrap_or(b.len());
        for len in 0..=64usize {
            let clean: Vec<u8> = (0..len).map(|i| 0x20 + (i * 7 % 95) as u8).collect();
            aligned(&clean, |b| assert_eq!(printable(b), len));
            for at in 0..len {
                for byte in [0, 0x1b, 0x1f, 0x20, 0x7e, 0x7f, 0x80, 0x9f, 0xc2, 0xe2, 0xff] {
                    let mut text = clean.clone();
                    text[at] = byte;
                    aligned(&text, |b| assert_eq!(printable(b), scalar(b), "len {len}, {byte:#x} at {at}"));
                }
            }
        }
        for byte in 0..=255u8 {
            assert_eq!(printable(&[byte; 17]), scalar(&[byte; 17]), "{byte:#x}");
        }
    }

    #[test]
    fn find_is_str_find() {
        // Few letters give many candidates that fail, and hits in each block and in the last one.
        let mut seed = 1u32;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as usize % n
        };
        for len in 0..=64usize {
            for _ in 0..40 {
                let hay: String = (0..len).map(|_| ['a', 'b', 'é', '日'][next(4)]).collect();
                let own: String = hay.chars().skip(next(len + 1)).take(next(len + 1)).collect();
                let other: String = (0..next(20)).map(|_| ['a', 'b', 'é'][next(3)]).collect();
                for needle in [own.as_str(), &other, "", "a", "é", "ab", "x", "a\0"] {
                    check_find(&hay, needle, hay.find(needle));
                }
            }
        }
    }

    fn check_find(hay: &str, needle: &str, want: Option<usize>) {
        aligned(hay.as_bytes(), |h| {
            assert_eq!(find(std::str::from_utf8(h).unwrap(), needle), want, "{needle:?} in {hay:?}");
        });
    }

    #[test]
    fn find_at_each_block_boundary() {
        for len in [1, 2, 16, 17, 20, 32, 33, 64] {
            let needle: String = ('A'..='z').cycle().take(len).collect();
            // The first and the last byte of the needle, but not the needle.
            let near = format!("{}{}", &needle[..len - 1], if len > 2 { "." } else { "" });
            for end in [0, 14, 15, 16, 17, 31, 32] {
                let dots = ".".repeat(end);
                check_find(&format!("{dots}{needle}"), &needle, Some(end));
                check_find(&format!("{needle}{dots}"), &needle, Some(0));
                check_find(&".".repeat(end + len), &needle, None);
                if len > 1 {
                    check_find(&format!("{dots}{near}"), &needle, None);
                }
            }
        }
    }

    #[test]
    fn find_with_a_candidate_at_each_place() {
        // Each place has the first and the last byte of the needle. They differ only near the end of the needle.
        for len in [3, 16, 20, SHORT, SHORT + 1, 64] {
            let needle = format!("{}ba", "a".repeat(len - 2));
            let text = "a".repeat(200);
            check_find(&text, &needle, None);
            check_find(&format!("{text}{needle}"), &needle, Some(200));
            check_find(&format!("{text}{needle}{text}"), &needle, Some(200));
        }
    }

    #[test]
    fn find_a_unicode_text_in_the_last_block() {
        // The last place is 20, so the last block moves back to the places 5 to 20.
        check_find(&format!("{}résumé", "x".repeat(20)), "résumé", Some(20));
        // The same first and last bytes come before it, in the first block and in the part that is read again.
        check_find("rasumé-rosumé-xrésumé", "résumé", Some(17));
        check_find(&format!("{}日本", "日".repeat(9)), "日本", Some(27));
    }

    #[test]
    fn newlines_is_the_scalar_count() {
        for len in 0..=64usize {
            for step in 1..=17 {
                let text: Vec<u8> = (0..len).map(|i| if i % step == 0 { b'\n' } else { b'\r' }).collect();
                aligned(&text, |b| assert_eq!(newlines(b), len.div_ceil(step), "len {len}, step {step}"));
            }
        }
        // More than 255 blocks of only newlines: no lane overflows.
        for len in [255 * 16, 255 * 16 + 1, 256 * 16, 3 * 255 * 16 + 5] {
            assert_eq!(newlines(&vec![b'\n'; len]), len);
        }
    }

    /// `text::clean` as it was before the fast path.
    #[test]
    fn clean_is_the_scalar_clean() {
        let scalar = |line: &str| {
            let (mut out, mut x) = (String::new(), 0);
            for c in line.chars() {
                let (shown, w) = crate::text::cell(c, x);
                out.extend(std::iter::repeat_n(shown, if c == '\t' { w } else { 1 }));
                x += w;
            }
            out
        };
        let odd = ["", "\0", "\x1b[31m", "\t", "\r", "\x7f", "\u{80}", "\u{9b}", "é", "日", "e\u{301}", "\u{202e}"];
        for len in 0..=64usize {
            let head: String = ('!'..='~').cycle().take(len).collect();
            for a in odd {
                for b in
                    odd.iter().chain(&["\u{2066}", "\u{200b}", "\u{feff}", "\u{e0041}", "👩\u{200d}🚀", "ﾊ\u{ff9e}"])
                {
                    let line = format!("{head}{a}mid\t{b}{head}");
                    assert_eq!(crate::text::clean(&line), scalar(&line), "{line:?}");
                }
            }
            assert_eq!(crate::text::clean(&head), head);
        }
    }
}
