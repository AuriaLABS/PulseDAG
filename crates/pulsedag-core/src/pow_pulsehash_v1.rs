//! PulseHash v1.1 — proof of work of native v3 headers (see `pow_v3`).
//!
//! No v3 network starts and nothing mines v3 in an ordinary build, so this
//! proof is INACTIVE. `canonical_pow_engine()` still names the v1/v2 proof.
//! Activation needs an explicit roadmap decision and independent
//! cryptographic review.
//!
//! Design goals (in priority order):
//! 1. Very cheap verification, suited to high-cadence DAG validation and to
//!    rejecting invalid headers cheaply (DoS).
//! 2. Low energy per hash.
//!
//! How it gets there, compared with kHeavyHash:
//! * Keccak-p[1600, 12] via TurboSHAKE256 (RFC 9861) instead of the 24-round
//!   Keccak-f[1600]: half the permutation work per hash.
//! * The 64x64 4-bit matrix is fixed per *chain* (derived from `chain_id`),
//!   not regenerated per header. Validators and miners build it once at
//!   startup, so verifying a header costs 3 short permutations + 4096 small
//!   MACs, with no PRNG and no rank check on the hot path.
//! * v1.1 removed the v1 per-epoch matrix: the epoch came from the header's
//!   claimed blue score, so a peer could force matrix rebuilds (DoS), and
//!   rotation served neither design goal.
//! * Matrix acceptance uses an exact integer rank over GF(65521), not f64.
//! * Own domain bytes and a matrix seed bound to the chain id: no stage is
//!   shared with Kaspa kHeavyHash hardware.
//!
//! The low-precision matrix-vector product stays as the "work core": it is
//! cheap in silicon and analog/photonic hardware, which serves goal 2.
//!
//! Specification (integers little-endian; TS256(D, M, L) = TurboSHAKE256):
//!
//! ```text
//! seed    = TS256(0x10, "PulseDAG/PulseHash/v1.1/matrix" || u32(len(chain_id)) || chain_id, 32)
//! M       = first 64x64 matrix from xoshiro256++(seed) with rank 64 over GF(65521);
//!           each u64 gives 16 entries, low nibble first, row-major
//! P       = TS256(0x11, pre_pow_bytes, 32)                       per template
//! S       = TS256(0x12, P || u64(nonce), 32)                     per nonce
//! v       = nibbles(S), high nibble of each byte first           (64 values)
//! w_i     = (sum_j M[i][j] * v_j) >> 10                          (0..=14)
//! X       = pack(w) XOR S
//! digest  = TS256(0x13, X, 32)
//! ```
//!
//! Valid when `digest` (as the current engine's 32-byte output) <= target.

use keccak::p1600;

pub const PULSEHASH_V1_NAME: &str = "pulsehash-v1.1";
pub const PULSEHASH_V1_ROUNDS: usize = 12;
const RANK_PRIME: u64 = 65_521;

const D_MATRIX: u8 = 0x10;
const D_PREHASH: u8 = 0x11;
const D_NONCE: u8 = 0x12;
const D_FINAL: u8 = 0x13;
const MATRIX_LABEL: &[u8] = b"PulseDAG/PulseHash/v1.1/matrix";

const N: usize = 64;
const RATE: usize = 136; // TurboSHAKE256 rate in bytes
type Matrix = [[u16; N]; N];

/// Generic TurboSHAKE256 (sponge over Keccak-p[1600,12]).
fn turboshake256(domain: u8, message: &[u8], out: &mut [u8]) {
    debug_assert!((0x01..=0x7f).contains(&domain));
    let mut state = [0_u64; 25];
    let mut block = [0_u8; RATE];
    let full = message.len() / RATE * RATE;
    for chunk in message[..full].chunks_exact(RATE) {
        absorb_block(&mut state, chunk);
    }
    let tail = &message[full..];
    block[..tail.len()].copy_from_slice(tail);
    block[tail.len()] ^= domain;
    block[RATE - 1] ^= 0x80;
    absorb_block(&mut state, &block);
    let mut offset = 0;
    loop {
        let n = (out.len() - offset).min(RATE);
        squeeze(&state, &mut out[offset..offset + n]);
        offset += n;
        if offset == out.len() {
            break;
        }
        p1600(&mut state, PULSEHASH_V1_ROUNDS);
    }
}

fn absorb_block(state: &mut [u64; 25], block: &[u8]) {
    for (lane, bytes) in state.iter_mut().zip(block.chunks_exact(8)) {
        *lane ^= u64::from_le_bytes(bytes.try_into().expect("8-byte lane"));
    }
    p1600(state, PULSEHASH_V1_ROUNDS);
}

fn squeeze(state: &[u64; 25], out: &mut [u8]) {
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = (state[i / 8] >> (8 * (i % 8))) as u8;
    }
}

struct Xoshiro256PlusPlus([u64; 4]);

impl Xoshiro256PlusPlus {
    fn from_seed(seed: [u8; 32]) -> Self {
        let mut s = [0_u64; 4];
        for (i, lane) in s.iter_mut().enumerate() {
            *lane = u64::from_le_bytes(seed[i * 8..i * 8 + 8].try_into().expect("8-byte lane"));
        }
        if s == [0; 4] {
            s[0] = 1; // all-zero is a fixed point; unreachable in practice
        }
        Self(s)
    }

    fn next(&mut self) -> u64 {
        let s = &mut self.0;
        let result = s[0].wrapping_add(s[3]).rotate_left(23).wrapping_add(s[0]);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }
}

fn mod_inv(a: u64) -> u64 {
    let (mut base, mut exp, mut acc) = (a % RANK_PRIME, RANK_PRIME - 2, 1_u64);
    while exp > 0 {
        if exp & 1 == 1 {
            acc = acc * base % RANK_PRIME;
        }
        base = base * base % RANK_PRIME;
        exp >>= 1;
    }
    acc
}

/// Exact rank over GF(65521). Rank 64 mod p implies rank 64 over Q.
fn rank_mod_p(matrix: &Matrix) -> usize {
    let mut m: Vec<[u64; N]> = matrix.iter().map(|row| row.map(u64::from)).collect();
    let mut rank = 0;
    for col in 0..N {
        let Some(pivot) = (rank..N).find(|&r| m[r][col] != 0) else {
            continue;
        };
        m.swap(rank, pivot);
        let inv = mod_inv(m[rank][col]);
        for cell in &mut m[rank][col..] {
            *cell = *cell * inv % RANK_PRIME;
        }
        let pivot_row = m[rank];
        for (r, row) in m.iter_mut().enumerate() {
            if r != rank && row[col] != 0 {
                let f = row[col];
                for (cell, &p) in row[col..].iter_mut().zip(&pivot_row[col..]) {
                    *cell = (*cell + RANK_PRIME - f * p % RANK_PRIME) % RANK_PRIME;
                }
            }
        }
        rank += 1;
    }
    rank
}

/// Upper bound on matrix draws. The entries are 4-bit values, not uniform
/// field elements; no exact singularity probability is assumed. Exhausting
/// the bound fails closed instead of looping.
pub const PULSEHASH_V1_MAX_MATRIX_ATTEMPTS: u32 = 16;

/// Study labels fit the v3 transaction binding and both checkpoint grammars.
/// The generic v3 header accepts a wider set. Do not widen this profile with it.
pub const PULSEHASH_V1_MAX_CHAIN_ID_BYTES: usize = 64;

fn valid_study_id(id: &str) -> bool {
    let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':');
    !id.is_empty() && id.len() <= PULSEHASH_V1_MAX_CHAIN_ID_BYTES && id.bytes().all(valid)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PulseHashV1Error {
    /// Outside the bounded ASCII study profile.
    InvalidChainId,
    /// No full-rank matrix within `PULSEHASH_V1_MAX_MATRIX_ATTEMPTS` draws.
    MatrixNotFound,
}

fn generate_matrix(seed: [u8; 32], max_attempts: u32) -> Result<Matrix, PulseHashV1Error> {
    let mut rng = Xoshiro256PlusPlus::from_seed(seed);
    for _ in 0..max_attempts {
        let mut matrix = [[0_u16; N]; N];
        for row in matrix.iter_mut() {
            for chunk in row.chunks_exact_mut(16) {
                let word = rng.next();
                for (k, cell) in chunk.iter_mut().enumerate() {
                    *cell = ((word >> (4 * k)) & 0xf) as u16;
                }
            }
        }
        if rank_mod_p(&matrix) == N {
            return Ok(matrix);
        }
    }
    Err(PulseHashV1Error::MatrixNotFound)
}

/// Per-chain context. Build once at node/miner startup from the locally pinned
/// chain identity and keep it; it is the only part that needs the PRNG and the
/// rank check. It must never be rebuilt from peer-supplied data.
#[derive(Clone)]
pub struct PulseHashV1Chain {
    matrix: Matrix,
}

impl PulseHashV1Chain {
    pub fn new(chain_id: &str) -> Result<Self, PulseHashV1Error> {
        Self::with_attempt_bound(chain_id, PULSEHASH_V1_MAX_MATRIX_ATTEMPTS)
    }

    fn with_attempt_bound(chain_id: &str, max_attempts: u32) -> Result<Self, PulseHashV1Error> {
        if !valid_study_id(chain_id) {
            return Err(PulseHashV1Error::InvalidChainId);
        }
        let id = chain_id.as_bytes();
        // Lossless: the length is at most 64.
        let mut msg = Vec::with_capacity(MATRIX_LABEL.len() + 4 + id.len());
        msg.extend_from_slice(MATRIX_LABEL);
        msg.extend_from_slice(&(id.len() as u32).to_le_bytes());
        msg.extend_from_slice(id);
        let mut seed = [0_u8; 32];
        turboshake256(D_MATRIX, &msg, &mut seed);
        Ok(Self {
            matrix: generate_matrix(seed, max_attempts)?,
        })
    }

    /// Nonce-independent state for one mining template / header preimage.
    pub fn template(&self, pre_pow_bytes: &[u8]) -> PulseHashV1Template<'_> {
        let mut prehash = [0_u8; 32];
        turboshake256(D_PREHASH, pre_pow_bytes, &mut prehash);
        // S = TS256(D_NONCE, P || nonce): 40-byte message fits one block.
        // Precompute every lane except lane 4 (the nonce).
        let mut base = [0_u64; 25];
        for (lane, bytes) in base.iter_mut().zip(prehash.chunks_exact(8)) {
            *lane = u64::from_le_bytes(bytes.try_into().expect("8-byte lane"));
        }
        base[5] ^= u64::from(D_NONCE); // byte 40
        base[16] ^= 0x80_u64 << 56; // byte 135
        PulseHashV1Template {
            matrix: &self.matrix,
            nonce_base: base,
        }
    }

    /// Full verification path for one header: what a validator runs.
    pub fn digest(&self, pre_pow_bytes: &[u8], nonce: u64) -> [u8; 32] {
        self.template(pre_pow_bytes).hash_nonce(nonce)
    }
}

pub struct PulseHashV1Template<'a> {
    matrix: &'a Matrix,
    nonce_base: [u64; 25],
}

impl PulseHashV1Template<'_> {
    pub fn hash_nonce(&self, nonce: u64) -> [u8; 32] {
        let mut state = self.nonce_base;
        state[4] ^= nonce;
        p1600(&mut state, PULSEHASH_V1_ROUNDS);
        let mut s = [0_u8; 32];
        squeeze(&state, &mut s);

        let mut v = [0_u16; N];
        for (i, byte) in s.iter().enumerate() {
            v[2 * i] = u16::from(byte >> 4);
            v[2 * i + 1] = u16::from(byte & 0xf);
        }
        let mut x = [0_u8; 32];
        for (i, out) in x.iter_mut().enumerate() {
            let (mut hi, mut lo) = (0_u16, 0_u16);
            let (even, odd) = (&self.matrix[2 * i], &self.matrix[2 * i + 1]);
            for j in 0..N {
                hi += even[j] * v[j];
                lo += odd[j] * v[j];
            }
            *out = (((hi >> 10) << 4) as u8 | (lo >> 10) as u8) ^ s[i];
        }

        // digest = TS256(D_FINAL, X): 32-byte message, one block.
        let mut fin = [0_u64; 25];
        for (lane, bytes) in fin.iter_mut().zip(x.chunks_exact(8)) {
            *lane = u64::from_le_bytes(bytes.try_into().expect("8-byte lane"));
        }
        fin[4] ^= u64::from(D_FINAL); // byte 32
        fin[16] ^= 0x80_u64 << 56; // byte 135
        p1600(&mut fin, PULSEHASH_V1_ROUNDS);
        let mut digest = [0_u8; 32];
        squeeze(&fin, &mut digest);
        digest
    }
}

// Keep the pre-genesis and configuration encodings shared by the existing
// test vectors and the opt-in daemon preflight. Neither is a public freeze.
#[cfg(any(test, feature = "pulsehash-study"))]
fn study_network_commitment(
    network: &str,
    algorithm_spec: [u8; 32],
    config: [u8; 32],
    recipe: &[u8],
) -> Option<String> {
    use sha2::{Digest, Sha256};

    const DOMAIN: &[u8] = b"PulseDAG/PulseHash/pre-genesis-study/v1";
    if !valid_study_id(network) || recipe.is_empty() || recipe.len() > 8192 {
        return None;
    }
    let mut h = Sha256::new();
    let field = |h: &mut Sha256, value: &[u8]| {
        Digest::update(h, (value.len() as u32).to_le_bytes());
        Digest::update(h, value);
    };
    field(&mut h, DOMAIN);
    field(&mut h, network.as_bytes());
    Digest::update(&mut h, algorithm_spec);
    Digest::update(&mut h, config);
    field(&mut h, recipe);
    Some(hex::encode(h.finalize()))
}

#[cfg(any(test, feature = "pulsehash-study"))]
fn study_config(k: u32) -> Option<Vec<u8>> {
    use crate::{
        monetary_v3::PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3,
        native_parent_dag_context_v3::MAX_DORMANT_V3_DAG_HEADERS,
        protocol::BLOCK_HEADER_VERSION_V3,
        retarget::{CONSENSUS_MIN_TARGET_BITS, CONSENSUS_POW_LIMIT_BITS},
        retarget_v3::{PRODUCTION_V3_MAX_FUTURE_DRIFT_NS, PRODUCTION_V3_RETARGET_WINDOW},
    };

    if k as usize > MAX_DORMANT_V3_DAG_HEADERS {
        return None;
    }
    let mut out = b"PulseDAG/PulseHash/config-study/v1".to_vec();
    out.extend_from_slice(&BLOCK_HEADER_VERSION_V3.to_le_bytes());
    out.extend_from_slice(&CONSENSUS_MIN_TARGET_BITS.to_le_bytes());
    out.extend_from_slice(&CONSENSUS_POW_LIMIT_BITS.to_le_bytes());
    out.extend_from_slice(&PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3.to_le_bytes());
    out.extend_from_slice(&(PRODUCTION_V3_RETARGET_WINDOW as u32).to_le_bytes());
    out.extend_from_slice(&PRODUCTION_V3_MAX_FUTURE_DRIFT_NS.to_le_bytes());
    out.extend_from_slice(&k.to_le_bytes());
    Some(out)
}

/// Reproduce the existing header-only K=32, eight-parent Q64 D=8 identity.
/// These commitments deliberately exclude monetary/admission policy and are
/// not sufficient to authorize a network or restore an accepted database.
#[cfg(feature = "pulsehash-study")]
pub fn derive_d8_k32_study_identity(
    label: &str,
    timestamp_ns: u64,
) -> Option<([u8; 32], String, String)> {
    use crate::{
        genesis_v3::dormant_native_genesis_envelope_v3_ns,
        header_v3::canonical_block_header_bytes_v3,
    };
    use sha2::{Digest, Sha256};

    // Restrict the preflight to the already published offline vector. Do not
    // derive a public identity or accept a runtime/environment override.
    if label != "study-testnet" || timestamp_ns != 1_800_000_000_000_000_001 {
        return None;
    }
    let spec = include_str!("../../../docs/fixtures/pulsehash_v1_1_study_spec.txt");
    let rules = include_str!("../../../docs/fixtures/pulsehash_v1_1_work_profile_d8.txt");
    let proof: [u8; 32] = Sha256::digest(spec.replace("\r\n", "\n").as_bytes()).into();
    let work: [u8; 32] = Sha256::digest(rules.replace("\r\n", "\n").as_bytes()).into();
    if hex::encode(proof) != "70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783"
        || hex::encode(work) != "aefa0aba21c331ddaa00269f771c4de68d7a646a5543f069f641a5785101eab6"
    {
        return None;
    }
    let mut config = b"PulseDAG/PulseHash/k-boundary/v1".to_vec();
    config.extend(study_config(32)?);
    config.extend(work);
    config.extend([64, 8]);
    let config_digest: [u8; 32] = Sha256::digest(config).into();

    let recipe = dormant_native_genesis_envelope_v3_ns(label, timestamp_ns).ok()?;
    let recipe_bytes = canonical_block_header_bytes_v3(&recipe.header, label).ok()?;
    let chain_id = study_network_commitment(label, proof, config_digest, &recipe_bytes)?;
    let genesis = dormant_native_genesis_envelope_v3_ns(&chain_id, timestamp_ns).ok()?;
    // Check that the selected algorithm can initialize within its bounded
    // matrix search. Genesis itself is unmined and creates no allocation.
    PulseHashV1Chain::new(&chain_id).ok()?;
    Some((config_digest, chain_id, genesis.hash))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::pow_native_kheavyhash::{native_kheavyhash_digest, NativeKHeavyHasher};
    use sha3::{
        digest::{ExtendableOutput, Update, XofReader},
        TurboShake256, TurboShake256Core,
    };

    const CHAIN: &str = "pulsedag-v3-pulsehash-test";
    const PRE: &[u8] = b"PulseDAG:PulseHash:v1:test-preimage";

    fn reference_ts256(domain: u8, msg: &[u8], len: usize) -> Vec<u8> {
        let mut h = TurboShake256::from_core(TurboShake256Core::new(domain));
        h.update(msg);
        let mut out = vec![0_u8; len];
        h.finalize_xof().read(&mut out);
        out
    }

    /// Straightforward spec implementation using the sha3 crate only.
    fn spec_digest(chain: &str, pre: &[u8], nonce: u64) -> [u8; 32] {
        let ctx = PulseHashV1Chain::new(chain).expect("valid chain id");
        let p = reference_ts256(D_PREHASH, pre, 32);
        let mut m = p.clone();
        m.extend_from_slice(&nonce.to_le_bytes());
        let s = reference_ts256(D_NONCE, &m, 32);
        let v: Vec<u32> = s
            .iter()
            .flat_map(|b| [u32::from(b >> 4), u32::from(b & 0xf)])
            .collect();
        let w: Vec<u8> = (0..N)
            .map(|i| {
                ((0..N)
                    .map(|j| u32::from(ctx.matrix[i][j]) * v[j])
                    .sum::<u32>()
                    >> 10) as u8
            })
            .collect();
        let x: Vec<u8> = (0..32)
            .map(|i| ((w[2 * i] << 4) | w[2 * i + 1]) ^ s[i])
            .collect();
        reference_ts256(D_FINAL, &x, 32).try_into().unwrap()
    }

    #[test]
    fn local_turboshake_matches_sha3_crate() {
        for len in [0, 1, 31, 32, 40, 135, 136, 137, 300] {
            let msg: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
            for out_len in [32, 200] {
                let mut ours = vec![0_u8; out_len];
                turboshake256(0x1f, &msg, &mut ours);
                assert_eq!(
                    ours,
                    reference_ts256(0x1f, &msg, out_len),
                    "len {len} out {out_len}"
                );
            }
        }
    }

    #[test]
    fn optimized_path_matches_spec() {
        let ctx = PulseHashV1Chain::new(CHAIN).expect("valid chain id");
        for nonce in [0, 1, 0xdead_beef, u64::MAX] {
            assert_eq!(ctx.digest(PRE, nonce), spec_digest(CHAIN, PRE, nonce));
        }
        assert_eq!(ctx.digest(b"", 0), spec_digest(CHAIN, b"", 0));
    }

    #[test]
    fn known_answer_vectors_are_stable() {
        // Self-generated pins: detect accidental changes, do not prove
        // correctness. An independent implementation must reproduce them.
        let got: Vec<String> = [(CHAIN, 0_u64), (CHAIN, u64::MAX), ("pulsedag-other", 42)]
            .iter()
            .map(|&(chain, nonce)| {
                hex::encode(
                    PulseHashV1Chain::new(chain)
                        .expect("valid chain id")
                        .digest(PRE, nonce),
                )
            })
            .collect();
        println!("PULSEHASH_V1_VECTORS {got:?}");
        assert_eq!(got, PINNED.to_vec());
    }

    const PINNED: [&str; 3] = [
        "0e90241551db24aaa9f147cb0f7f824c89abecc3f60ebf6e0dd8b097da289758",
        "5dc56fea9215c6519069b8e657de330475266c5c74d86d36c4adb9a24e0d419f",
        "eed3db4b8646808ecd30d9a27f18cf1c64e1ce11d2aa8f3b3067b52af31b5ed9",
    ];

    #[test]
    fn chain_matrices_are_full_rank_stable_and_chain_bound() {
        let a = PulseHashV1Chain::new(CHAIN).expect("valid chain id");
        let b = PulseHashV1Chain::new(CHAIN).expect("valid chain id");
        let c = PulseHashV1Chain::new("another-chain").expect("valid chain id");
        for ctx in [&a, &b, &c] {
            assert_eq!(rank_mod_p(&ctx.matrix), N);
        }
        assert_eq!(a.matrix, b.matrix);
        assert_ne!(a.matrix, c.matrix);
        // Length-prefixed chain id: no ambiguity between ids that share bytes.
        assert_ne!(
            PulseHashV1Chain::new("ab").expect("valid chain id").matrix,
            PulseHashV1Chain::new("a").expect("valid chain id").matrix
        );
    }

    /// Golden vectors generated by the independent pure-Python oracle
    /// (`scripts/pulsehash_v1_1_oracle.py`), written from the specification.
    #[test]
    fn matches_independent_python_oracle_vectors() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_v1_1_vectors.json"
        ))
        .expect("vector fixture parses");
        let vectors = fixture["vectors"].as_array().expect("vector list");
        assert!(vectors.len() >= 10);
        for v in vectors {
            let ctx =
                PulseHashV1Chain::new(v["chain_id"].as_str().unwrap()).expect("valid chain id");
            let pre = hex::decode(v["pre_pow_hex"].as_str().unwrap()).unwrap();
            let nonce: u64 = v["nonce"].as_str().unwrap().parse().unwrap();
            assert_eq!(
                hex::encode(ctx.digest(&pre, nonce)),
                v["digest"].as_str().unwrap(),
                "vector {}",
                v["name"]
            );
        }
    }

    /// Consensus-level vectors from the Python oracle: the node's own v3 shape
    /// gate, canonical mining preimage and `compare_pow_hash_to_target` must
    /// reach the same accept/reject decision and digest.
    #[test]
    fn matches_independent_consensus_vectors() {
        use crate::{
            header_v3::{
                canonical_mining_preimage_bytes_v3, validate_block_header_v3_shape, BlockHeaderV3,
            },
            pow::compare_pow_hash_to_target,
        };
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_v1_1_consensus_vectors.json"
        ))
        .expect("consensus fixture parses");
        let vectors = fixture["vectors"].as_array().expect("vector list");
        assert_eq!(vectors.len(), 9);
        for v in vectors {
            let name = v["name"].as_str().unwrap();
            let chain = v["chain_id"].as_str().unwrap();
            let header: BlockHeaderV3 = serde_json::from_value(v["header"].clone()).unwrap();
            let mut target = [0_u8; 32];
            target.copy_from_slice(&hex::decode(v["target"].as_str().unwrap()).unwrap());
            let expect_accept = v["expect"] == "accept";

            if validate_block_header_v3_shape(&header, chain).is_err() {
                assert!(!expect_accept, "{name}: shape-invalid header must reject");
                assert!(
                    v.get("digest").is_none(),
                    "{name}: oracle also rejected early"
                );
                continue;
            }
            let pre = canonical_mining_preimage_bytes_v3(&header, chain).unwrap();
            assert_eq!(
                hex::encode(&pre),
                v["pre_pow_hex"].as_str().unwrap(),
                "{name}"
            );
            let digest = PulseHashV1Chain::new(chain)
                .expect("valid chain id")
                .digest(&pre, header.nonce);
            assert_eq!(hex::encode(digest), v["digest"].as_str().unwrap(), "{name}");
            assert_eq!(
                compare_pow_hash_to_target(&digest, &target),
                expect_accept,
                "{name}"
            );
            if name == "old-kheavyhash-work" {
                // The same work is valid under native KHeavyHash: old work is
                // rejected because the algorithm changed, not by accident.
                let old = native_kheavyhash_digest(&pre, header.nonce);
                assert!(compare_pow_hash_to_target(&old, &target), "{name}");
            }
        }
    }

    /// Difficulty-bits vectors from the Python oracle: header bits go through
    /// the node's own `validate_v3_pow_target`, `target_from_bits` and
    /// `v3_pow_preimage_bytes`; chain identity is checked via the v3 block hash.
    #[test]
    fn matches_independent_bits_and_identity_vectors() {
        use crate::{
            header_v3::{compute_block_hash_v3, BlockHeaderV3},
            pow::{compare_pow_hash_to_target, target_from_bits},
            pow_v3::{v3_pow_preimage_bytes, validate_v3_pow_target},
        };
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_v1_1_bits_vectors.json"
        ))
        .expect("bits fixture parses");
        let vectors = fixture["vectors"].as_array().expect("vector list");
        assert_eq!(vectors.len(), 9);
        for v in vectors {
            let name = v["name"].as_str().unwrap();
            let chain = v["chain_id"].as_str().unwrap();
            let header: BlockHeaderV3 = serde_json::from_value(v["header"].clone()).unwrap();
            let target = target_from_bits(header.difficulty);
            assert_eq!(hex::encode(target), v["target"].as_str().unwrap(), "{name}");
            let bits_valid = v["bits_valid"].as_bool().unwrap();
            assert_eq!(
                validate_v3_pow_target(header.difficulty).is_ok(),
                bits_valid,
                "{name}"
            );
            let preimage = v3_pow_preimage_bytes(&header, chain);
            if !bits_valid {
                assert!(
                    preimage.is_err(),
                    "{name}: invalid bits must stop before hashing"
                );
                assert_eq!(v["expect"], "reject", "{name}");
                continue;
            }
            let pre = preimage.unwrap();
            assert_eq!(
                hex::encode(&pre),
                v["pre_pow_hex"].as_str().unwrap(),
                "{name}"
            );
            let digest = PulseHashV1Chain::new(chain)
                .expect("valid chain id")
                .digest(&pre, header.nonce);
            assert_eq!(hex::encode(digest), v["digest"].as_str().unwrap(), "{name}");
            assert_eq!(
                compare_pow_hash_to_target(&digest, &target),
                v["expect"] == "accept",
                "{name}"
            );
        }

        // Same work meets the target on two chains: PoW binds the chain only
        // probabilistically; the chain-bound block hash is the deterministic part.
        let identity = &fixture["identity"];
        let header: BlockHeaderV3 = serde_json::from_value(identity["header"].clone()).unwrap();
        let chains = identity["chains"].as_object().unwrap();
        assert_eq!(chains.len(), 2);
        let mut hashes = Vec::new();
        for (chain, row) in chains {
            let pre = v3_pow_preimage_bytes(&header, chain).unwrap();
            let digest = PulseHashV1Chain::new(chain)
                .expect("valid chain id")
                .digest(&pre, header.nonce);
            assert_eq!(
                hex::encode(digest),
                row["digest"].as_str().unwrap(),
                "{chain}"
            );
            assert!(compare_pow_hash_to_target(
                &digest,
                &target_from_bits(header.difficulty)
            ));
            let hash = compute_block_hash_v3(&header, chain).unwrap();
            assert_eq!(hash, row["block_hash_v3"].as_str().unwrap(), "{chain}");
            hashes.push(hash);
        }
        assert_ne!(hashes[0], hashes[1]);
    }

    #[test]
    fn rank_detects_singular_matrices() {
        let mut m = PulseHashV1Chain::new(CHAIN).expect("valid chain id").matrix;
        m[9] = m[2];
        assert!(rank_mod_p(&m) < N);
        assert_eq!(rank_mod_p(&[[0; N]; N]), 0);
    }

    #[test]
    fn differs_from_kheavyhash() {
        let ctx = PulseHashV1Chain::new(CHAIN).expect("valid chain id");
        for nonce in 0..64 {
            assert_ne!(ctx.digest(PRE, nonce), native_kheavyhash_digest(PRE, nonce));
        }
    }

    #[test]
    fn avalanche_and_balance() {
        let ctx = PulseHashV1Chain::new(CHAIN).expect("valid chain id");
        let base = ctx.digest(PRE, 42);
        let mut flipped = 0_u32;
        for bit in 0..64 {
            let mut pre = PRE.to_vec();
            pre[bit / 8] ^= 1 << (bit % 8);
            let d = ctx.digest(&pre, 42);
            flipped += base
                .iter()
                .zip(d.iter())
                .map(|(a, b)| (a ^ b).count_ones())
                .sum::<u32>();
        }
        let mean = f64::from(flipped) / 64.0;
        assert!((112.0..144.0).contains(&mean), "avalanche mean {mean}");

        let t = ctx.template(PRE);
        let ones: u32 = (0..2048_u64)
            .map(|n| t.hash_nonce(n).iter().map(|b| b.count_ones()).sum::<u32>())
            .sum();
        let ratio = f64::from(ones) / (2048.0 * 256.0);
        assert!((0.495..0.505).contains(&ratio), "ones ratio {ratio}");
    }

    #[test]
    fn construction_is_bounded_and_fails_closed() {
        assert_eq!(
            PulseHashV1Chain::new("").err(),
            Some(PulseHashV1Error::InvalidChainId)
        );
        let max = "x".repeat(PULSEHASH_V1_MAX_CHAIN_ID_BYTES);
        assert!(PulseHashV1Chain::new(&max).is_ok());
        assert_eq!(
            PulseHashV1Chain::new(&format!("{max}x")).err(),
            Some(PulseHashV1Error::InvalidChainId)
        );
        // Every pinned chain id finds a full-rank matrix on the first draw, so
        // the bound changes no published vector.
        for chain in [
            "a",
            "ab",
            CHAIN,
            "pulsedag-other",
            "pulsedag-testnet-v3",
            "pulsedag-other-v3",
        ] {
            let first =
                PulseHashV1Chain::with_attempt_bound(chain, 1).expect("first draw has rank 64");
            assert_eq!(
                first.matrix,
                PulseHashV1Chain::new(chain).expect("valid").matrix
            );
        }
        // With no attempts allowed, construction fails instead of looping.
        assert_eq!(
            PulseHashV1Chain::with_attempt_bound(CHAIN, 0).err(),
            Some(PulseHashV1Error::MatrixNotFound)
        );
    }

    /// Diagnostic controls for the matrix cost (#1631 review). They reuse this
    /// module's own Keccak-p[1600,12], absorb and squeeze code paths, so the only
    /// difference from `hash_nonce` is the matrix product and XOR. They are not
    /// protocol algorithms and their outputs are never compared across networks.
    fn control_nonce_stage(t: &PulseHashV1Template<'_>, nonce: u64) -> [u8; 32] {
        let mut state = t.nonce_base;
        state[4] ^= nonce;
        p1600(&mut state, PULSEHASH_V1_ROUNDS);
        let mut s = [0_u8; 32];
        squeeze(&state, &mut s);
        s
    }

    /// Same two Keccak-p[1600,12] calls as PulseHash, final stage over S directly.
    fn control_two_stage_without_matrix(t: &PulseHashV1Template<'_>, nonce: u64) -> [u8; 32] {
        let s = control_nonce_stage(t, nonce);
        let mut fin = [0_u64; 25];
        for (lane, bytes) in fin.iter_mut().zip(s.chunks_exact(8)) {
            *lane = u64::from_le_bytes(bytes.try_into().expect("8-byte lane"));
        }
        fin[4] ^= u64::from(D_FINAL);
        fin[16] ^= 0x80_u64 << 56;
        p1600(&mut fin, PULSEHASH_V1_ROUNDS);
        let mut digest = [0_u8; 32];
        squeeze(&fin, &mut digest);
        digest
    }

    #[test]
    fn matrix_controls_share_the_nonce_stage_and_differ_only_by_the_matrix() {
        let ctx = PulseHashV1Chain::new(CHAIN).expect("valid chain id");
        let t = ctx.template(PRE);
        let prehash = reference_ts256(D_PREHASH, PRE, 32);
        for nonce in [0_u64, 1, 0x0123_4567_89ab_cdef, u64::MAX] {
            let s = control_nonce_stage(&t, nonce);
            let expected_s =
                reference_ts256(D_NONCE, &[&prehash[..], &nonce.to_le_bytes()].concat(), 32);
            assert_eq!(
                s.to_vec(),
                expected_s,
                "nonce stage is TS256(0x12, P || nonce)"
            );
            let two_stage = control_two_stage_without_matrix(&t, nonce);
            assert_eq!(two_stage.to_vec(), reference_ts256(D_FINAL, &s, 32));
            assert_ne!(
                two_stage,
                t.hash_nonce(nonce),
                "the matrix must change the digest"
            );
        }
    }

    #[test]
    #[ignore = "benchmark: cargo test --release -p pulsedag-core --lib pow_pulsehash_v1 -- --ignored --nocapture --test-threads=1"]
    fn bench_pulsehash_matrix_cost_against_controls() {
        use std::{hint::black_box, time::Instant};
        const ITERS: u64 = 200_000;
        const ROUNDS: usize = 7;
        let ctx = PulseHashV1Chain::new(CHAIN).expect("valid chain id");
        let t = ctx.template(PRE);
        type Mode<'m> = (&'static str, &'m dyn Fn(u64) -> [u8; 32]);
        let modes: [Mode<'_>; 3] = [
            ("A nonce stage only (1 x Keccak-p12)", &|n| {
                control_nonce_stage(&t, n)
            }),
            ("B two stages, no matrix (2 x Keccak-p12)", &|n| {
                control_two_stage_without_matrix(&t, n)
            }),
            ("C PulseHash v1.1 (2 x Keccak-p12 + matrix)", &|n| {
                t.hash_nonce(n)
            }),
        ];
        let mut samples = vec![Vec::with_capacity(ROUNDS); modes.len()];
        let mut checksum = [0_u8; 3];
        for round in 0..ROUNDS {
            // Rotate the order every round so drift does not favour one mode.
            for k in 0..modes.len() {
                let m = (round + k) % modes.len();
                let start = Instant::now();
                let mut acc = 0_u8;
                for n in 0..ITERS {
                    acc ^= black_box(modes[m].1(black_box(n)))[0];
                }
                samples[m].push(start.elapsed().as_nanos() as f64 / ITERS as f64);
                checksum[m] ^= acc;
            }
        }
        let median = |v: &mut Vec<f64>| {
            v.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
            (v[v.len() / 2], v[0], v[v.len() - 1])
        };
        let stats: Vec<_> = samples.iter_mut().map(median).collect();
        for ((name, _), (med, lo, hi)) in modes.iter().zip(&stats) {
            println!("BENCH control  ns/hash : {name}: median {med:.1} [{lo:.1}, {hi:.1}]");
        }
        let (a, b, c) = (stats[0].0, stats[1].0, stats[2].0);
        println!(
            "BENCH control  ratios  : C/B {:.3}x | C/A {:.3}x | matrix+XOR ~{:.1} ns/hash ({:.0}% of C)",
            c / b,
            c / a,
            c - b,
            100.0 * (c - b) / c
        );

        // Validator cost: prehash of a fresh header plus one nonce evaluation.
        let headers: Vec<Vec<u8>> = (0..20_000_u32)
            .map(|i| [PRE, &i.to_le_bytes()].concat())
            .collect();
        let mut verify = [Vec::with_capacity(ROUNDS), Vec::with_capacity(ROUNDS)];
        for round in 0..ROUNDS {
            for k in 0..2 {
                let m = (round + k) % 2;
                let start = Instant::now();
                for h in &headers {
                    let t = ctx.template(black_box(h));
                    black_box(if m == 0 {
                        control_two_stage_without_matrix(&t, 7)
                    } else {
                        t.hash_nonce(7)
                    });
                }
                verify[m].push(start.elapsed().as_nanos() as f64 / headers.len() as f64);
            }
        }
        let (vb, vc) = (median(&mut verify[0]).0, median(&mut verify[1]).0);
        println!(
            "BENCH control  verify  : two stages without matrix {vb:.1} ns/hdr | PulseHash {vc:.1} ns/hdr | C/B {:.3}x",
            vc / vb
        );
        println!(
            "BENCH control  checksum: {checksum:?} (anti dead-code; not compared across machines)"
        );
    }

    #[test]
    #[ignore = "benchmark: cargo test --release -p pulsedag-core --lib pow_pulsehash_v1 -- --ignored --nocapture --test-threads=1"]
    fn bench_pulsehash_v1_vs_kheavyhash() {
        use std::{hint::black_box, time::Instant};
        let iters = 200_000_u64;
        let per = |d: std::time::Duration, n: u64| d.as_nanos() as f64 / n as f64;

        // Mining: hashes per second on a fixed template.
        let ctx = PulseHashV1Chain::new(CHAIN).expect("valid chain id");
        let t = ctx.template(PRE);
        let start = Instant::now();
        for n in 0..iters {
            black_box(t.hash_nonce(black_box(n)));
        }
        let ph_mine = per(start.elapsed(), iters);
        let k = NativeKHeavyHasher::new(PRE);
        let start = Instant::now();
        for n in 0..iters {
            black_box(k.hash_nonce(black_box(n)));
        }
        let kh_mine = per(start.elapsed(), iters);

        // Verification: one header each time (different preimages).
        let headers: Vec<Vec<u8>> = (0..2_000_u32)
            .map(|i| [PRE, &i.to_le_bytes()].concat())
            .collect();
        let start = Instant::now();
        for h in &headers {
            black_box(ctx.digest(h, 7));
        }
        let ph_verify = per(start.elapsed(), headers.len() as u64);
        let start = Instant::now();
        for h in &headers {
            black_box(native_kheavyhash_digest(h, 7));
        }
        let kh_verify = per(start.elapsed(), headers.len() as u64);

        let start = Instant::now();
        let builds = 50;
        for e in 0..builds {
            black_box(PulseHashV1Chain::new(&format!("chain-{e}")).expect("valid chain id"));
        }
        let chain_build = per(start.elapsed(), builds);

        println!("BENCH mining   ns/hash : pulsehash {ph_mine:.0} | kheavyhash {kh_mine:.0} | speedup {:.2}x", kh_mine / ph_mine);
        println!("BENCH verify   ns/hdr  : pulsehash {ph_verify:.0} | kheavyhash {kh_verify:.0} | speedup {:.1}x", kh_verify / ph_verify);
        println!("BENCH chain build ns   : {chain_build:.0} (once at startup)");
    }

    // Research-only fair comparison: identical framing and same Rust crypto
    // crate for both XOFs, rather than optimized Turbo vs generic SHAKE.
    const ROUND_STUDY_LABEL: &[u8] = b"PulseDAG/PulseHash/round-study/v1";

    fn round_study_xof(full: bool, stage: u8, message: &[u8]) -> [u8; 32] {
        let mut out = [0_u8; 32];
        if full {
            let mut h = sha3::Shake256::default();
            h.update(ROUND_STUDY_LABEL);
            h.update(&[stage]);
            h.update(message);
            h.finalize_xof().read(&mut out);
        } else {
            let mut h = TurboShake256::from_core(TurboShake256Core::new(0x1f));
            h.update(ROUND_STUDY_LABEL);
            h.update(&[stage]);
            h.update(message);
            h.finalize_xof().read(&mut out);
        }
        out
    }

    fn round_study_nonce(full: bool, prehash: &[u8; 32], nonce: u64) -> [u8; 32] {
        let mut input = [0_u8; 40];
        input[..32].copy_from_slice(prehash);
        input[32..].copy_from_slice(&nonce.to_le_bytes());
        round_study_xof(full, 2, &input)
    }

    pub(crate) fn shake24_probe(pre: &[u8], nonce: u64) -> [u8; 32] {
        let p = round_study_xof(true, 1, pre);
        let a = round_study_nonce(true, &p, nonce);
        round_study_xof(true, 3, &a)
    }

    #[test]
    fn round_study_matches_independent_js_pins() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_round_study_vectors.json"
        ))
        .unwrap();
        let rows = fixture["vectors"].as_array().unwrap();
        assert_eq!(rows.len(), 10);
        for row in rows {
            let pre = hex::decode(row["pre_pow_hex"].as_str().unwrap()).unwrap();
            let nonce: u64 = row["nonce"].as_str().unwrap().parse().unwrap();
            for (full, key) in [(false, "turbo12"), (true, "shake24")] {
                let p = round_study_xof(full, 1, &pre);
                let a = round_study_nonce(full, &p, nonce);
                let b = round_study_xof(full, 3, &a);
                for (value, field) in [(p, "prehash"), (a, "nonce_stage"), (b, "two_stage")] {
                    assert_eq!(hex::encode(value), row[key][field].as_str().unwrap());
                }
            }
        }
    }

    #[test]
    #[ignore = "informational release benchmark; run serially"]
    fn bench_round_study_same_crate() {
        use std::{hint::black_box, time::Instant};

        const HASHES: u64 = 100_000;
        const HEADERS: usize = 10_000;
        const ROUNDS: usize = 5;
        let mut mining = [Vec::new(), Vec::new()];
        let mut verify = [Vec::new(), Vec::new()];
        let pre = [7_u8; 150];
        for round in 0..ROUNDS {
            for i in 0..2 {
                let m = (round + i) % 2;
                let full = m == 1;
                let p = round_study_xof(full, 1, &pre);
                let start = Instant::now();
                for n in 0..HASHES {
                    let a = round_study_nonce(full, &p, black_box(n));
                    black_box(round_study_xof(full, 3, &a));
                }
                mining[m].push(start.elapsed().as_nanos() as f64 / HASHES as f64);
                let start = Instant::now();
                for n in 0..HEADERS {
                    let mut header = pre;
                    header[..8].copy_from_slice(&(n as u64).to_le_bytes());
                    let p = round_study_xof(full, 1, black_box(&header));
                    let a = round_study_nonce(full, &p, 7);
                    black_box(round_study_xof(full, 3, &a));
                }
                verify[m].push(start.elapsed().as_nanos() as f64 / HEADERS as f64);
            }
        }
        for (m, name) in ["TurboSHAKE256-12", "SHAKE256-24"].iter().enumerate() {
            mining[m].sort_by(f64::total_cmp);
            verify[m].sort_by(f64::total_cmp);
            println!(
                "BENCH round-study {name}: {:.1} ns/hash | {:.1} ns/header (median)",
                mining[m][ROUNDS / 2],
                verify[m][ROUNDS / 2]
            );
        }
    }

    #[test]
    fn pre_genesis_commitment_matches_independent_sha256_pins() {
        let cases = [
            (
                "study-testnet",
                17,
                34,
                b"synthetic-genesis-recipe".as_slice(),
                "b025a9b39a84657d6cc100493c96cd677955b52d11e8eb606a9740a8610228a0",
            ),
            (
                "study-mainnet",
                17,
                34,
                b"synthetic-genesis-recipe".as_slice(),
                "dc9ea6a1f1481a4c0305759340de4e6843d5fdb45440d0671d46a2020a9b5c4e",
            ),
            (
                "study-testnet",
                18,
                34,
                b"synthetic-genesis-recipe".as_slice(),
                "92a5c43ad932e59933fdaf42f03561d070077d57e36b68029f32cab10ba4043c",
            ),
            (
                "study-testnet",
                17,
                35,
                b"synthetic-genesis-recipe".as_slice(),
                "bba206d903f035f919dbb86de317d734e43be4f13d958c2228c5ebd2d448d2a9",
            ),
            (
                "study-testnet",
                17,
                34,
                b"synthetic-genesis-recipe!".as_slice(),
                "8bf540a044923c753d09dbab8e8f64fd5e8cf6dfe5d7d80acc527766ad9d38d0",
            ),
        ];
        for (network, algorithm, config, recipe, pin) in cases {
            assert_eq!(
                study_network_commitment(network, [algorithm; 32], [config; 32], recipe).as_deref(),
                Some(pin)
            );
        }
        for network in ["", "has space", "é", &"x".repeat(65)] {
            assert!(study_network_commitment(network, [17; 32], [34; 32], b"x").is_none());
        }
        for recipe in [b"".as_slice(), &[0_u8; 8193]] {
            assert!(
                study_network_commitment("study-testnet", [17; 32], [34; 32], recipe).is_none()
            );
        }
    }

    #[test]
    fn pre_genesis_commitment_binds_real_dormant_genesis_without_cycle() {
        use crate::{
            genesis_v3::{
                dormant_native_genesis_envelope_v3_ns, verify_dormant_native_genesis_freeze_v3_ns,
            },
            header_v3::canonical_block_header_bytes_v3,
        };

        // Synthetic study timestamps, not a launch freeze.
        let make = |network: &str, algorithm: u8, config: u8, time: u64| {
            let recipe = dormant_native_genesis_envelope_v3_ns(network, time).unwrap();
            let bytes = canonical_block_header_bytes_v3(&recipe.header, network).unwrap();
            let chain =
                study_network_commitment(network, [algorithm; 32], [config; 32], &bytes).unwrap();
            let genesis = dormant_native_genesis_envelope_v3_ns(&chain, time).unwrap();
            assert!(genesis.transactions.is_empty());
            assert_eq!(genesis.header.nonce, 0);
            assert_eq!(genesis.header, recipe.header);
            assert_eq!(chain.len(), 64);
            assert!(PulseHashV1Chain::new(&chain).is_ok());
            verify_dormant_native_genesis_freeze_v3_ns(&genesis, &chain, time, &genesis.hash)
                .unwrap();
            (chain, genesis)
        };
        let time = 1_800_000_000_000_000_001;
        let (chain, genesis) = make("study-testnet", 17, 34, time);
        let (same_chain, same_genesis) = make("study-testnet", 17, 34, time);
        assert_eq!(chain, same_chain);
        assert_eq!(genesis.hash, same_genesis.hash);
        for (other_chain, other_genesis) in [
            make("study-mainnet", 17, 34, time),
            make("study-testnet", 18, 34, time),
            make("study-testnet", 17, 35, time),
            make("study-testnet", 17, 34, time + 1),
        ] {
            assert_ne!(chain, other_chain);
            assert_ne!(genesis.hash, other_genesis.hash);
            assert!(verify_dormant_native_genesis_freeze_v3_ns(
                &other_genesis,
                &chain,
                time,
                &genesis.hash,
            )
            .is_err());
        }
    }

    #[test]
    fn study_labels_have_one_profile_for_matrix_and_commitment() {
        use crate::tx_v3::MAX_CHAIN_ID_BYTES_V3;

        assert_eq!(PULSEHASH_V1_MAX_CHAIN_ID_BYTES, MAX_CHAIN_ID_BYTES_V3);
        let valid = |id: &str| study_network_commitment(id, [1; 32], [2; 32], b"x").is_some();
        for label in ["a", "Z9-_.:", &"x".repeat(64)] {
            assert!(valid(label));
            assert!(PulseHashV1Chain::new(label).is_ok());
        }
        let long = "x".repeat(65);
        for id in ["", &long, "a b", "a\0", "é", "a/b", "a\n", "a\x7f", "!"] {
            assert!(!valid(id));
            // No draws allowed. Invalid inputs must fail before matrix generation.
            let error = PulseHashV1Chain::with_attempt_bound(id, 0).err();
            assert_eq!(error, Some(PulseHashV1Error::InvalidChainId));
        }
        assert!(study_network_commitment("a", [1; 32], [2; 32], &[0; 8192]).is_some());
    }

    pub(crate) fn study_config(k: u32) -> Option<Vec<u8>> {
        super::study_config(k)
    }

    pub(crate) fn fork_study_spec_digest(control: bool) -> [u8; 32] {
        use sha2::{Digest, Sha256};

        if control {
            Sha256::digest(b"PulseDAG/PulseHash/round-study/v1/SHAKE256-24").into()
        } else {
            let profile = include_str!("../../../docs/fixtures/pulsehash_v1_1_study_spec.txt");
            Sha256::digest(profile.replace("\r\n", "\n").as_bytes()).into()
        }
    }

    pub(crate) fn fork_study_chain(control: bool, recipe: &[u8], config: &[u8]) -> String {
        use sha2::{Digest, Sha256};

        let spec = fork_study_spec_digest(control);
        let config = Sha256::digest(config);
        study_network_commitment("study-testnet", spec, config.into(), recipe).unwrap()
    }

    fn identity_vectors() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../docs/fixtures/pulsehash_v1_1_identity_vectors.json"
        ))
        .unwrap()
    }

    #[test]
    fn study_reproduces_config_genesis_and_transaction_binding() {
        use crate::{
            genesis_v3::{
                dormant_native_genesis_envelope_v3_ns, verify_dormant_native_genesis_freeze_v3_ns,
            },
            header_v3::canonical_block_header_bytes_v3,
            tx_v3::ChainBindingV3,
        };
        use sha2::{Digest, Sha256};

        let data = identity_vectors();
        let profile = include_str!("../../../docs/fixtures/pulsehash_v1_1_study_spec.txt");
        let spec: [u8; 32] = Sha256::digest(profile.replace("\r\n", "\n").as_bytes()).into();
        assert_eq!(hex::encode(spec), data["spec_sha256"].as_str().unwrap());
        assert!(study_config(129).is_none());
        let rows = data["identities"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        for row in rows {
            let label = row["label"].as_str().unwrap();
            let time = row["time_ns"].as_str().unwrap().parse().unwrap();
            let k = u32::try_from(row["trial_k"].as_u64().unwrap()).unwrap();
            let config = study_config(k).unwrap();
            assert_eq!(hex::encode(&config), row["config_hex"].as_str().unwrap());
            let hash: [u8; 32] = Sha256::digest(&config).into();
            assert_eq!(hex::encode(hash), row["config_sha256"].as_str().unwrap());

            let initial = dormant_native_genesis_envelope_v3_ns(label, time).unwrap();
            let recipe = canonical_block_header_bytes_v3(&initial.header, label).unwrap();
            let chain = study_network_commitment(label, spec, hash, &recipe).unwrap();
            assert_eq!(chain, row["chain"].as_str().unwrap());
            let genesis = dormant_native_genesis_envelope_v3_ns(&chain, time).unwrap();
            let pin = row["genesis"].as_str().unwrap();
            verify_dormant_native_genesis_freeze_v3_ns(&genesis, &chain, time, pin).unwrap();
            let raw = hex::decode(pin).unwrap().try_into().unwrap();
            let binding = ChainBindingV3::new(chain.clone(), raw).unwrap();
            assert_eq!(binding.chain_id(), chain);
            assert_eq!(hex::encode(binding.genesis_hash()), genesis.hash);
        }
    }

    #[test]
    fn study_work_cannot_replace_genesis_ancestry_or_expected_bits() {
        use std::collections::BTreeMap;

        use crate::{
            genesis_v3::dormant_native_genesis_envelope_v3_ns,
            header_v3::BlockHeaderV3,
            native_ghostdag_policy_candidate_v3::derive_dormant_native_v3_ghostdag_trial as trial,
            pow::{compare_pow_hash_to_target, target_from_bits},
            pow_v3::v3_pow_preimage_bytes,
            retarget_context_v3::expected_difficulty_for_selected_parent_v3_ns as retarget,
        };

        let data = identity_vectors();
        let local = &data["identities"][0];
        let chain = local["chain"].as_str().unwrap();
        let time = local["time_ns"].as_str().unwrap().parse().unwrap();
        let k = usize::try_from(local["trial_k"].as_u64().unwrap()).unwrap();
        let genesis = dormant_native_genesis_envelope_v3_ns(chain, time).unwrap();
        let tip = genesis.hash;
        assert_eq!(tip, local["genesis"].as_str().unwrap());
        let headers = BTreeMap::from([(tip.clone(), genesis.header)]);
        let ctx = PulseHashV1Chain::new(chain).unwrap();
        let children = data["children"].as_array().unwrap();
        assert_eq!(children.len(), 3);
        for probe in children {
            let h: BlockHeaderV3 = serde_json::from_value(probe["header"].clone()).unwrap();
            let name = probe["name"].as_str().unwrap();
            let pre = v3_pow_preimage_bytes(&h, chain).unwrap();
            let digest = ctx.template(&pre).hash_nonce(h.nonce);
            assert_eq!(digest, ctx.digest(&pre, h.nonce));
            assert_eq!(hex::encode(digest), probe["digest"].as_str().unwrap());
            let target = target_from_bits(h.difficulty);
            assert!(compare_pow_hash_to_target(&digest, &target));

            // Only genesis is in the parent DAG. No non-genesis KHeavyHash proof
            // is consumed and the child is never inserted into the DAG.
            let dag = trial(chain, time, &tip, &h.parents, &headers, k);
            if name == "foreign-parent" {
                assert!(dag.is_err());
                continue;
            }
            let dag = dag.unwrap();
            let meta = &dag.blocks[&tip];
            assert_eq!(meta.blue_work.decimal(), "0");
            let selected = BTreeMap::from([(tip.clone(), meta.selected_parent.clone())]);
            let decision = retarget(chain, &tip, &headers, &selected).unwrap();
            match name {
                "local" => assert_eq!(h.difficulty, decision.expected_bits),
                "wrong-bits" => assert_ne!(h.difficulty, decision.expected_bits),
                _ => panic!("unexpected first-child probe"),
            }
        }
    }
}
