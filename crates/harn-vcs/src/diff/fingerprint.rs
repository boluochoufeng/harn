//! Deterministic SHA-256 hunk fingerprinting invariant to line-number shifts.

use std::fmt::Write as _;

use harn_protocol::{DiffLine, DiffLineKind};

/// Version prefix for [`DiffHunk::hunk_fingerprint`] digests so future normalization changes stay distinguishable.
const HUNK_FINGERPRINT_PREFIX: &str = "v1:";

/// Number of leading SHA-256 digest bytes (128 bits -> 32 lowercase hex chars) encoded in each
/// [`DiffHunk::hunk_fingerprint`].
const HUNK_FINGERPRINT_BYTES: usize = 16;

/// SHA-256 round constants defined in FIPS 180-4 §4.2.2.
const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// SHA-256 initial hash values defined in FIPS 180-4 §5.3.3.
const SHA256_H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// Computes a deterministic, line-shift-invariant content fingerprint (`v1:<32-hex>`) for a hunk.
///
/// The digest hashes each line's [`DiffLineKind`] tag and length-delimited content while
/// intentionally omitting line numbers and `@@ ... @@` headers so pure line shifts preserve the
/// exact same fingerprint.
#[must_use]
pub fn compute_hunk_fingerprint(lines: &[DiffLine]) -> String {
    let mut hasher = Sha256::new();
    for line in lines {
        let kind_tag: u8 = match line.kind {
            DiffLineKind::Context => b' ',
            DiffLineKind::Added => b'+',
            DiffLineKind::Deleted => b'-',
            _ => b'?',
        };
        hasher.update(&[kind_tag]);
        let len_u64 = u64::try_from(line.content.len()).unwrap_or(u64::MAX);
        hasher.update(&len_u64.to_be_bytes());
        hasher.update(line.content.as_bytes());
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(HUNK_FINGERPRINT_PREFIX.len() + HUNK_FINGERPRINT_BYTES * 2);
    out.push_str(HUNK_FINGERPRINT_PREFIX);
    for byte in &digest[..HUNK_FINGERPRINT_BYTES] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Pure safe-Rust FIPS 180-4 SHA-256 incremental hasher (avoids adding an external crypto crate
/// solely for deterministic content fingerprinting).
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len_bytes: u64,
}

impl Sha256 {
    const fn new() -> Self {
        Self {
            state: SHA256_H0,
            buf: [0u8; 64],
            buf_len: 0,
            total_len_bytes: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.total_len_bytes = self
            .total_len_bytes
            .wrapping_add(u64::try_from(input.len()).unwrap_or(u64::MAX));

        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }

        while input.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&input[..64]);
            self.compress(&block);
            input = &input[64..];
        }

        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len_bytes.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf.fill(0);
        } else {
            self.buf[self.buf_len..56].fill(0);
        }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut digest = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            digest[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    #[expect(
        clippy::many_single_char_names,
        reason = "Matches FIPS 180-4 SHA-256 working variables a..=h"
    )]
    fn compress(&mut self, block: &[u8; 64]) {
        let mut schedule = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            schedule[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = schedule[i - 15].rotate_right(7)
                ^ schedule[i - 15].rotate_right(18)
                ^ (schedule[i - 15] >> 3);
            let s1 = schedule[i - 2].rotate_right(17)
                ^ schedule[i - 2].rotate_right(19)
                ^ (schedule[i - 2] >> 10);
            schedule[i] = schedule[i - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(schedule[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha256_hex(input: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(input);
        let digest = h.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            let _ = write!(hex, "{b:02x}");
        }
        hex
    }

    #[test]
    fn sha256_matches_nist_fips_180_4_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Verify incremental multi-chunk update matches single-shot update.
        let payload = b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu";
        let mut inc = Sha256::new();
        for chunk in payload.chunks(7) {
            inc.update(chunk);
        }
        let mut hex = String::with_capacity(64);
        for b in inc.finalize() {
            let _ = write!(hex, "{b:02x}");
        }
        assert_eq!(
            hex,
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
        );
    }

    #[test]
    fn hunk_fingerprint_is_invariant_to_line_shifts_and_sensitive_to_edits() {
        let base_lines = vec![
            DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(10),
                new_line: Some(10),
                content: "fn alpha() {".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Deleted,
                old_line: Some(11),
                new_line: None,
                content: "    old();".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(11),
                content: "    new();".to_owned(),
            },
        ];
        let shifted_lines = vec![
            DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(110),
                new_line: Some(115),
                content: "fn alpha() {".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Deleted,
                old_line: Some(111),
                new_line: None,
                content: "    old();".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(116),
                content: "    new();".to_owned(),
            },
        ];
        let modified_lines = vec![
            DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(10),
                new_line: Some(10),
                content: "fn alpha() {".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Deleted,
                old_line: Some(11),
                new_line: None,
                content: "    old();".to_owned(),
            },
            DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(11),
                content: "    newer();".to_owned(),
            },
        ];

        let fp1 = compute_hunk_fingerprint(&base_lines);
        let fp2 = compute_hunk_fingerprint(&shifted_lines);
        let fp3 = compute_hunk_fingerprint(&modified_lines);

        assert!(fp1.starts_with("v1:"));
        assert_eq!(fp1.len(), 3 + 32);
        assert_eq!(fp1, fp2);
        assert_ne!(fp1, fp3);
    }
}
