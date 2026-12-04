//! Bech32m (BIP-350) encoding for `pulseq1` addresses (PQ-05 decision W6, #1601).
//!
//! In-repo implementation so no new dependency enters the shared lockfile. It is
//! checked against the official BIP-350 test strings (sipa/bech32 reference tests,
//! commit 7a7d7ab). Not cryptography: the checksum only detects typing errors.

const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const BECH32M_CONST: u32 = 0x2bc8_30a3;
const MAX_LEN: usize = 90;
const CHECKSUM_LEN: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Bech32mError {
    TooLong,
    InvalidCharacter,
    MixedCase,
    MissingSeparator,
    EmptyHrp,
    TooShortChecksum,
    InvalidChecksum,
    InvalidPadding,
}

fn polymod(values: impl Iterator<Item = u8>) -> u32 {
    const GEN: [u32; 5] = [
        0x3b6a_57b2,
        0x2650_8e6d,
        0x1ea1_19fa,
        0x3d42_33dd,
        0x2a14_62b3,
    ];
    let mut chk: u32 = 1;
    for v in values {
        let top = chk >> 25;
        chk = ((chk & 0x01ff_ffff) << 5) ^ u32::from(v);
        for (i, g) in GEN.iter().enumerate() {
            if (top >> i) & 1 == 1 {
                chk ^= g;
            }
        }
    }
    chk
}

fn hrp_expand(hrp: &[u8]) -> impl Iterator<Item = u8> + '_ {
    hrp.iter()
        .map(|c| c >> 5)
        .chain(std::iter::once(0))
        .chain(hrp.iter().map(|c| c & 31))
}

/// Encodes lowercase `hrp` and 5-bit `data` as a Bech32m string.
pub(crate) fn encode(hrp: &str, data: &[u8]) -> String {
    debug_assert!(data.iter().all(|d| *d < 32));
    let pm = polymod(
        hrp_expand(hrp.as_bytes())
            .chain(data.iter().copied())
            .chain([0u8; CHECKSUM_LEN]),
    ) ^ BECH32M_CONST;
    let mut out = String::with_capacity(hrp.len() + 1 + data.len() + CHECKSUM_LEN);
    out.push_str(hrp);
    out.push('1');
    for d in data {
        out.push(char::from(CHARSET[usize::from(*d)]));
    }
    for i in 0..CHECKSUM_LEN {
        let d = (pm >> (5 * (5 - i))) & 31;
        out.push(char::from(CHARSET[d as usize]));
    }
    out
}

/// Decodes a Bech32m string following BIP-350. Returns the lowercase HRP and the
/// 5-bit data without the checksum. All-uppercase input is accepted here; callers
/// that require canonical lowercase must check that themselves.
pub(crate) fn decode(s: &str) -> Result<(String, Vec<u8>), Bech32mError> {
    if s.len() > MAX_LEN {
        return Err(Bech32mError::TooLong);
    }
    let bytes = s.as_bytes();
    if bytes.iter().any(|b| !(33..=126).contains(b)) {
        return Err(Bech32mError::InvalidCharacter);
    }
    let has_lower = bytes.iter().any(u8::is_ascii_lowercase);
    let has_upper = bytes.iter().any(u8::is_ascii_uppercase);
    if has_lower && has_upper {
        return Err(Bech32mError::MixedCase);
    }
    let lower = s.to_ascii_lowercase();
    let pos = lower.rfind('1').ok_or(Bech32mError::MissingSeparator)?;
    if pos == 0 {
        return Err(Bech32mError::EmptyHrp);
    }
    if pos + 1 + CHECKSUM_LEN > lower.len() {
        return Err(Bech32mError::TooShortChecksum);
    }
    let hrp = &lower[..pos];
    let mut data = Vec::with_capacity(lower.len() - pos - 1);
    for c in lower[pos + 1..].bytes() {
        let v = CHARSET
            .iter()
            .position(|x| *x == c)
            .ok_or(Bech32mError::InvalidCharacter)?;
        data.push(u8::try_from(v).expect("charset index < 32"));
    }
    if polymod(hrp_expand(hrp.as_bytes()).chain(data.iter().copied())) != BECH32M_CONST {
        return Err(Bech32mError::InvalidChecksum);
    }
    data.truncate(data.len() - CHECKSUM_LEN);
    Ok((hrp.to_string(), data))
}

/// Regroups 8-bit bytes into 5-bit groups, zero-padding the last group.
pub(crate) fn to_5bit(bytes: &[u8]) -> Vec<u8> {
    let mut acc: u32 = 0;
    let mut bits = 0;
    let mut out = Vec::with_capacity(bytes.len() * 8 / 5 + 1);
    for b in bytes {
        acc = (acc << 8) | u32::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(((acc >> bits) & 31) as u8);
        }
    }
    if bits > 0 {
        out.push(((acc << (5 - bits)) & 31) as u8);
    }
    out
}

/// Regroups 5-bit groups into bytes. Rejects non-zero padding and more than four
/// leftover bits, so every byte string has exactly one valid encoding.
pub(crate) fn from_5bit(groups: &[u8]) -> Result<Vec<u8>, Bech32mError> {
    let mut acc: u32 = 0;
    let mut bits = 0;
    let mut out = Vec::with_capacity(groups.len() * 5 / 8);
    for g in groups {
        acc = (acc << 5) | u32::from(*g);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    if bits >= 5 || (acc << (8 - bits)) & 0xff != 0 {
        return Err(Bech32mError::InvalidPadding);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Official BIP-350 vectors (sipa/bech32 ref/python/tests.py, commit 7a7d7ab).
    const VALID: &[&str] = &[
        "A1LQFN3A",
        "a1lqfn3a",
        "an83characterlonghumanreadablepartthatcontainsthetheexcludedcharactersbioandnumber11sg7hg6",
        "abcdef1l7aum6echk45nj3s0wdvt2fg8x9yrzpqzd3ryx",
        "11llllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllllludsr8",
        "split1checkupstagehandshakeupstreamerranterredcaperredlc445v",
        "?1v759aa",
    ];

    const INVALID: &[&str] = &[
        " 1xj0phk",
        "\x7f1g6xzxy",
        "\u{80}1vctc34",
        "an84characterslonghumanreadablepartthatcontainsthetheexcludedcharactersbioandnumber11d6pts4",
        "qyrz8wqd2c9m",
        "1qyrz8wqd2c9m",
        "y1b0jsk6g",
        "lt1igcx5c0",
        "in1muywd",
        "mm1crxm3i",
        "au1s5cgom",
        "M1VUXWEZ",
        "16plkw9",
        "1p2gdwpf",
    ];

    #[test]
    fn official_valid_vectors_decode_and_reencode() {
        for v in VALID {
            let (hrp, data) = decode(v).unwrap_or_else(|e| panic!("{v}: {e:?}"));
            assert_eq!(encode(&hrp, &data), v.to_ascii_lowercase(), "{v}");
        }
    }

    #[test]
    fn official_valid_vectors_fail_after_one_character_change() {
        // Same mutation as the reference tests: flip the first data character.
        for v in VALID {
            let pos = v.rfind('1').unwrap();
            let mut chars: Vec<char> = v.chars().collect();
            chars[pos + 1] = char::from(u8::try_from(chars[pos + 1]).unwrap() ^ 1);
            let mutated: String = chars.into_iter().collect();
            assert!(decode(&mutated).is_err(), "{mutated}");
        }
    }

    #[test]
    fn official_invalid_vectors_are_rejected() {
        for v in INVALID {
            assert!(decode(v).is_err(), "{v:?} must be rejected");
        }
    }

    #[test]
    fn five_bit_conversion_round_trips_and_rejects_bad_padding() {
        for len in [0usize, 1, 20, 32, 33] {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(from_5bit(&to_5bit(&bytes)).unwrap(), bytes);
        }
        // 32 bytes need 52 groups with 4 padding bits; a set padding bit is rejected.
        let mut groups = to_5bit(&[0xffu8; 32]);
        *groups.last_mut().unwrap() |= 1;
        assert_eq!(from_5bit(&groups), Err(Bech32mError::InvalidPadding));
    }
}
