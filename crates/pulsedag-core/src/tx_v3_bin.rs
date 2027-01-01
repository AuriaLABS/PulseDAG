//! Canonical tagged binary v3 transaction codec (PQ-04 D8, #1601, #1608).
//!
//! **The only v3 encoding.** `signing_message_v3`, `compute_txid_v3`,
//! `compute_wtxid_v3` and the mempool size in `tx_v3.rs` are defined by these bytes
//! and `bin1` domains. The former textual `pqc1` preimages are retired, with no
//! fallback. v3 remains dormant: nothing here activates admission, relay or storage.
//!
//! Wire layout (`TxV3Bin`), all integers little-endian:
//!
//! | field | bytes |
//! |---|---|
//! | version | u32 (= 3) |
//! | input_count | u16, 1 ..= [`MAX_INPUTS_V3_BIN`] |
//! | inputs | input_count × [`INPUT_RECORD_BYTES`] |
//! | output_count | u16, 1 ..= [`MAX_OUTPUTS_V3_BIN`] |
//! | outputs | output_count × [`OUTPUT_RECORD_BYTES`] |
//! | fee, nonce | u64, u64 |
//!
//! Input record: prev_txid (32), prev_index (u32), auth_suite (u8 = 0x01),
//! Ed25519 public key (32), ML-DSA-65 public key (1,952), Ed25519 signature (64),
//! ML-DSA-65 signature (3,309).
//!
//! Output record: address_kind (u8 = 0x01, `pulseq` v0), commitment (32), amount (u64).
//! A classical `pulse1` output cannot be represented (PQ-07 by construction).
//!
//! The dormant reward claim (zero inputs) is **not** a spend and has its own fixed
//! 65-byte record and `reward-claim` domain ([`encode_reward_claim_v3_bin`]),
//! recognizable by `input_count = 0` at the same header offset (PQ-04 §2.1). The
//! spend parser is not relaxed and nothing falls back from one parser to the other.
//!
//! Records have a fixed size per tag, so the decoder checks the exact total length
//! before decoding any record and never allocates from untrusted counts beyond the caps.

use std::collections::HashSet;

use sha2::{Digest, Sha256};

use crate::{
    decode_hybrid_public_key_v1, decode_hybrid_signature_v1, decode_pq_address_v1,
    encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
    errors::PulseError,
    pq_address_from_commitment_v1,
    tx_v3::{ChainBindingV3, GENESIS_HASH_BYTES_V3},
    types::{OutPoint, Transaction, TxInput, TxOutput},
    ED25519_PUBLIC_KEY_BYTES, ED25519_SIGNATURE_BYTES, ML_DSA_65_PUBLIC_KEY_BYTES,
    ML_DSA_65_SIGNATURE_BYTES, TRANSACTION_VERSION_V3,
};

/// `auth_suite` tag: hybrid Ed25519 AND ML-DSA-65, version 1. Only defined value.
pub const AUTH_SUITE_HYBRID_ED25519_ML_DSA_65_V1: u8 = 0x01;
/// `address_kind` tag: `pulseq` v0 SHA3-256 commitment. Only defined value.
pub const ADDRESS_KIND_PULSEQ_V0: u8 = 0x01;

const TXID_BYTES: usize = 32;
const COMMITMENT_BYTES: usize = 32;

/// 32 + 4 + 1 + 32 + 1,952 + 64 + 3,309.
pub const INPUT_RECORD_BYTES: usize = TXID_BYTES
    + 4
    + 1
    + ED25519_PUBLIC_KEY_BYTES
    + ML_DSA_65_PUBLIC_KEY_BYTES
    + ED25519_SIGNATURE_BYTES
    + ML_DSA_65_SIGNATURE_BYTES;
/// 1 + 32 + 8.
pub const OUTPUT_RECORD_BYTES: usize = 1 + COMMITMENT_BYTES + 8;

/// **Provisional** cap pending PQ-10 resource policy. Bounds parser allocation.
pub const MAX_INPUTS_V3_BIN: u16 = 64;
/// **Provisional** cap pending PQ-10 resource policy. Bounds parser allocation.
pub const MAX_OUTPUTS_V3_BIN: u16 = 256;

const HEADER_BYTES: usize = 4 + 2;
const TRAILER_BYTES: usize = 8 + 8;

pub(crate) const UNSIGNED_TX_V3_BIN_DOMAIN: &[u8] = b"PulseDAG:unsigned-tx:v3:bin1";
pub(crate) const TX_V3_BIN_DOMAIN: &[u8] = b"PulseDAG:tx:v3:bin1";

fn codec_error(reason: impl std::fmt::Display) -> PulseError {
    PulseError::InvalidTransaction(format!("transaction/binary v3: {reason}"))
}

/// Exact spend wire size for the given counts, or `None` when a count is outside
/// `1..=` its cap. Checked arithmetic: never panics or wraps on untrusted counts.
pub fn transaction_v3_bin_len(input_count: usize, output_count: usize) -> Option<usize> {
    if !(1..=usize::from(MAX_INPUTS_V3_BIN)).contains(&input_count)
        || !(1..=usize::from(MAX_OUTPUTS_V3_BIN)).contains(&output_count)
    {
        return None;
    }
    input_count
        .checked_mul(INPUT_RECORD_BYTES)?
        .checked_add(output_count.checked_mul(OUTPUT_RECORD_BYTES)?)?
        .checked_add(HEADER_BYTES + 2 + TRAILER_BYTES)
}

/// Largest transaction the provisional caps allow.
pub fn max_transaction_v3_bin_len() -> usize {
    transaction_v3_bin_len(
        usize::from(MAX_INPUTS_V3_BIN),
        usize::from(MAX_OUTPUTS_V3_BIN),
    )
    .expect("caps are in range and their size fits in usize")
}

/// Validated, byte-level view of one input.
struct InputParts {
    prev_txid: [u8; TXID_BYTES],
    prev_index: u32,
    ed25519_public: Vec<u8>,
    ml_dsa_65_public: Vec<u8>,
}

fn parse_txid_hex(txid: &str) -> Result<[u8; TXID_BYTES], PulseError> {
    if txid.len() != TXID_BYTES * 2
        || !txid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(codec_error(
            "previous txid must be 64 lowercase hex characters",
        ));
    }
    let bytes = hex::decode(txid).map_err(codec_error)?;
    Ok(bytes
        .try_into()
        .expect("64 hex characters decode to 32 bytes"))
}

fn check_counts(inputs: usize, outputs: usize) -> Result<(), PulseError> {
    if inputs == 0 || inputs > usize::from(MAX_INPUTS_V3_BIN) {
        return Err(codec_error(format!(
            "input count {inputs} outside 1..={MAX_INPUTS_V3_BIN}"
        )));
    }
    if outputs == 0 || outputs > usize::from(MAX_OUTPUTS_V3_BIN) {
        return Err(codec_error(format!(
            "output count {outputs} outside 1..={MAX_OUTPUTS_V3_BIN}"
        )));
    }
    Ok(())
}

/// Validates the parts shared by the signed wire bytes and the unsigned preimage.
fn validated_inputs(tx: &Transaction) -> Result<Vec<InputParts>, PulseError> {
    if tx.version != TRANSACTION_VERSION_V3 {
        return Err(codec_error(format!(
            "version must be {TRANSACTION_VERSION_V3}, got {}",
            tx.version
        )));
    }
    check_counts(tx.inputs.len(), tx.outputs.len())?;
    let mut seen = HashSet::with_capacity(tx.inputs.len());
    let mut parts = Vec::with_capacity(tx.inputs.len());
    for input in &tx.inputs {
        let prev_txid = parse_txid_hex(&input.previous_output.txid)?;
        if !seen.insert((prev_txid, input.previous_output.index)) {
            return Err(codec_error("duplicate previous outpoint"));
        }
        let keys = decode_hybrid_public_key_v1(&input.public_key)?;
        parts.push(InputParts {
            prev_txid,
            prev_index: input.previous_output.index,
            ed25519_public: keys.ed25519,
            ml_dsa_65_public: keys.ml_dsa_65,
        });
    }
    Ok(parts)
}

fn output_commitment(output: &TxOutput) -> Result<[u8; COMMITMENT_BYTES], PulseError> {
    let commitment = decode_pq_address_v1(&output.address)?;
    if commitment == [0u8; COMMITMENT_BYTES] {
        return Err(codec_error("zero output commitment"));
    }
    Ok(commitment)
}

fn put_count(out: &mut Vec<u8>, count: usize) {
    out.extend_from_slice(
        &u16::try_from(count)
            .expect("count checked against cap")
            .to_le_bytes(),
    );
}

fn put_outputs(out: &mut Vec<u8>, tx: &Transaction) -> Result<(), PulseError> {
    put_count(out, tx.outputs.len());
    for output in &tx.outputs {
        out.push(ADDRESS_KIND_PULSEQ_V0);
        out.extend_from_slice(&output_commitment(output)?);
        out.extend_from_slice(&output.amount.to_le_bytes());
    }
    Ok(())
}

/// Encodes a signed v3 transaction as canonical `TxV3Bin` wire bytes.
pub fn encode_transaction_v3_bin(tx: &Transaction) -> Result<Vec<u8>, PulseError> {
    let parts = validated_inputs(tx)?;
    let mut out = Vec::with_capacity(
        transaction_v3_bin_len(tx.inputs.len(), tx.outputs.len())
            .expect("counts checked by validated_inputs"),
    );
    out.extend_from_slice(&tx.version.to_le_bytes());
    put_count(&mut out, parts.len());
    for (input, part) in tx.inputs.iter().zip(&parts) {
        let signature = decode_hybrid_signature_v1(&input.signature)?;
        out.extend_from_slice(&part.prev_txid);
        out.extend_from_slice(&part.prev_index.to_le_bytes());
        out.push(AUTH_SUITE_HYBRID_ED25519_ML_DSA_65_V1);
        out.extend_from_slice(&part.ed25519_public);
        out.extend_from_slice(&part.ml_dsa_65_public);
        out.extend_from_slice(&signature.ed25519);
        out.extend_from_slice(&signature.ml_dsa_65);
    }
    put_outputs(&mut out, tx)?;
    out.extend_from_slice(&tx.fee.to_le_bytes());
    out.extend_from_slice(&tx.nonce.to_le_bytes());
    debug_assert_eq!(
        Some(out.len()),
        transaction_v3_bin_len(tx.inputs.len(), tx.outputs.len())
    );
    Ok(out)
}

fn put_len_prefixed(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(
        &u32::try_from(bytes.len())
            .expect("length exceeds u32::MAX")
            .to_le_bytes(),
    );
    out.extend_from_slice(bytes);
}

fn put_binding(out: &mut Vec<u8>, domain: &[u8], binding: &ChainBindingV3) {
    put_len_prefixed(out, domain);
    put_len_prefixed(out, binding.chain_id().as_bytes());
    out.extend_from_slice(binding.genesis_hash());
}

/// D8 unsigned **identity preimage**: binary fields without signatures, bound to
/// chain and genesis. Its SHA-256 is the txid. Since PQ-04 D9 it is **not** signed
/// directly: signers sign [`signature_message_v3_bin`], a fixed-length digest of it.
pub fn signing_message_v3_bin(
    tx: &Transaction,
    binding: &ChainBindingV3,
) -> Result<Vec<u8>, PulseError> {
    let parts = validated_inputs(tx)?;
    let mut out = Vec::with_capacity(
        64 + GENESIS_HASH_BYTES_V3
            + parts.len()
                * (INPUT_RECORD_BYTES - ED25519_SIGNATURE_BYTES - ML_DSA_65_SIGNATURE_BYTES)
            + tx.outputs.len() * OUTPUT_RECORD_BYTES
            + 32,
    );
    put_binding(&mut out, UNSIGNED_TX_V3_BIN_DOMAIN, binding);
    out.extend_from_slice(&tx.version.to_le_bytes());
    put_count(&mut out, parts.len());
    for part in &parts {
        out.extend_from_slice(&part.prev_txid);
        out.extend_from_slice(&part.prev_index.to_le_bytes());
        out.push(AUTH_SUITE_HYBRID_ED25519_ML_DSA_65_V1);
        out.extend_from_slice(&part.ed25519_public);
        out.extend_from_slice(&part.ml_dsa_65_public);
    }
    put_outputs(&mut out, tx)?;
    out.extend_from_slice(&tx.fee.to_le_bytes());
    out.extend_from_slice(&tx.nonce.to_le_bytes());
    Ok(out)
}

/// PQ-04 D9 domain of the fixed-length signature message (owner decision 2026-12-06,
/// #1601).
pub const TX_SIGNATURE_V3_DOMAIN: &[u8] = b"PulseDAG:tx-sig:v3:bin1:sha3-512";

/// Length of the D9 signature message: u32 LE domain length, domain, SHA3-512 digest.
pub const SIGNATURE_MESSAGE_V3_BYTES: usize = 4 + TX_SIGNATURE_V3_DOMAIN.len() + 64;

/// PQ-04 D9: the exact bytes both hybrid components sign for every input.
///
/// `u32 LE len(domain) || domain || SHA3-512(signing_message_v3_bin(tx, binding))`,
/// 100 bytes for any transaction. Every input of a transaction signs the same
/// message, so per-input verification no longer hashes the whole preimage (which
/// carries every input's ML-DSA-65 public key) and total cost is linear in the
/// input count. Chain and genesis binding stay inside the digested preimage. The
/// first four bytes (`20000000`) differ from the retired direct `bin1` message
/// (`1c000000`), so old signatures never verify and there is no fallback.
/// SHA3-512 keeps 256-bit collision resistance, matching ML-DSA-65's 512-bit `mu`.
pub fn signature_message_v3_bin(
    tx: &Transaction,
    binding: &ChainBindingV3,
) -> Result<[u8; SIGNATURE_MESSAGE_V3_BYTES], PulseError> {
    use sha3::Sha3_512;
    let digest = Sha3_512::digest(signing_message_v3_bin(tx, binding)?);
    let mut out = [0u8; SIGNATURE_MESSAGE_V3_BYTES];
    let domain_len = TX_SIGNATURE_V3_DOMAIN.len();
    // The domain is a short constant; the cast cannot truncate.
    out[..4].copy_from_slice(&(domain_len as u32).to_le_bytes());
    out[4..4 + domain_len].copy_from_slice(TX_SIGNATURE_V3_DOMAIN);
    out[4 + domain_len..].copy_from_slice(&digest);
    Ok(out)
}

/// D8 transaction identity: SHA-256 of [`signing_message_v3_bin`].
pub fn compute_txid_v3_bin(
    tx: &Transaction,
    binding: &ChainBindingV3,
) -> Result<String, PulseError> {
    Ok(hex::encode(Sha256::digest(signing_message_v3_bin(
        tx, binding,
    )?)))
}

/// D8 witness identity: SHA-256 of the bin1 domain, chain binding and wire bytes.
pub fn compute_wtxid_v3_bin(
    tx: &Transaction,
    binding: &ChainBindingV3,
) -> Result<String, PulseError> {
    Ok(wtxid_from_wire_v3_bin(
        &encode_transaction_v3_bin(tx)?,
        binding,
    ))
}

/// wtxid of wire bytes already produced by [`encode_transaction_v3_bin`], so callers
/// that also need the wire (size budgets) encode once.
pub(crate) fn wtxid_from_wire_v3_bin(wire: &[u8], binding: &ChainBindingV3) -> String {
    let mut preimage = Vec::with_capacity(64 + GENESIS_HASH_BYTES_V3 + wire.len());
    put_binding(&mut preimage, TX_V3_BIN_DOMAIN, binding);
    preimage.extend_from_slice(wire);
    hex::encode(Sha256::digest(preimage))
}

/// Size of the reward-claim record (PQ-04 §2.1): version (4), input_count = 0 (2),
/// output_count = 1 (2), one output record (41), fee (8), nonce (8).
pub const REWARD_CLAIM_V3_BIN_BYTES: usize = 4 + 2 + 2 + OUTPUT_RECORD_BYTES + 8 + 8;

pub(crate) const REWARD_CLAIM_V3_BIN_DOMAIN: &[u8] = b"PulseDAG:reward-claim:v3:bin1";

fn reward_error(reason: impl std::fmt::Display) -> PulseError {
    PulseError::InvalidTransaction(format!("transaction/reward-claim v3: {reason}"))
}

/// Encodes the dormant reward claim as its fixed 65-byte record (PQ-04 §2.1).
///
/// Requires exactly: version 3, zero inputs, one `pulseq` output with a nonzero
/// commitment and amount 0, fee 0. No signature fields; issuance is not encoded
/// (settlement, not the record, authorizes it).
pub fn encode_reward_claim_v3_bin(
    tx: &Transaction,
) -> Result<[u8; REWARD_CLAIM_V3_BIN_BYTES], PulseError> {
    if tx.version != TRANSACTION_VERSION_V3 {
        return Err(reward_error(format!(
            "version must be {TRANSACTION_VERSION_V3}"
        )));
    }
    if !tx.inputs.is_empty() || tx.outputs.len() != 1 {
        return Err(reward_error("requires zero inputs and exactly one output"));
    }
    if tx.outputs[0].amount != 0 || tx.fee != 0 {
        return Err(reward_error("amount and fee must be zero"));
    }
    let mut out = [0u8; REWARD_CLAIM_V3_BIN_BYTES];
    out[0..4].copy_from_slice(&tx.version.to_le_bytes());
    out[4..6].copy_from_slice(&0u16.to_le_bytes());
    out[6..8].copy_from_slice(&1u16.to_le_bytes());
    out[8] = ADDRESS_KIND_PULSEQ_V0;
    out[9..41].copy_from_slice(&output_commitment(&tx.outputs[0])?);
    // amount (41..49) and fee (49..57) stay zero.
    out[57..65].copy_from_slice(&tx.nonce.to_le_bytes());
    Ok(out)
}

/// Decodes a reward-claim record. Exact length and every fixed field are checked
/// before conversion; the returned `txid` is empty (identity is chain-bound).
pub fn decode_reward_claim_v3_bin(bytes: &[u8]) -> Result<Transaction, PulseError> {
    let bytes: &[u8; REWARD_CLAIM_V3_BIN_BYTES] = bytes.try_into().map_err(|_| {
        reward_error(format!(
            "length {} is not exactly {REWARD_CLAIM_V3_BIN_BYTES}",
            bytes.len()
        ))
    })?;
    let mut r = Reader {
        bytes: bytes.as_slice(),
        pos: 0,
    };
    let version = r.u32()?;
    let inputs = r.u16()?;
    let outputs = r.u16()?;
    let kind = r.u8()?;
    let commitment: [u8; COMMITMENT_BYTES] = r.array()?;
    let amount = r.u64()?;
    let fee = r.u64()?;
    let nonce = r.u64()?;
    if version != TRANSACTION_VERSION_V3 || inputs != 0 || outputs != 1 {
        return Err(reward_error("header must be version 3, 0 inputs, 1 output"));
    }
    if kind != ADDRESS_KIND_PULSEQ_V0 {
        return Err(reward_error(format!("unknown address_kind 0x{kind:02x}")));
    }
    if commitment == [0u8; COMMITMENT_BYTES] {
        return Err(reward_error("zero output commitment"));
    }
    if amount != 0 || fee != 0 {
        return Err(reward_error("amount and fee must be zero"));
    }
    Ok(Transaction {
        txid: String::new(),
        version,
        inputs: Vec::new(),
        outputs: vec![TxOutput {
            address: pq_address_from_commitment_v1(&commitment),
            amount,
        }],
        fee,
        nonce,
    })
}

/// Reward-claim identity: SHA-256 of the `reward-claim:v3:bin1` domain, chain
/// binding and the 65-byte record. It is also the claim's witness identity (the
/// record has no signatures). Spend identities never use this domain.
pub fn compute_reward_claim_id_v3_bin(
    tx: &Transaction,
    binding: &ChainBindingV3,
) -> Result<String, PulseError> {
    Ok(reward_claim_id_from_record_v3_bin(
        &encode_reward_claim_v3_bin(tx)?,
        binding,
    ))
}

pub(crate) fn reward_claim_id_from_record_v3_bin(
    record: &[u8; REWARD_CLAIM_V3_BIN_BYTES],
    binding: &ChainBindingV3,
) -> String {
    let mut preimage = Vec::with_capacity(64 + GENESIS_HASH_BYTES_V3 + record.len());
    put_binding(&mut preimage, REWARD_CLAIM_V3_BIN_DOMAIN, binding);
    preimage.extend_from_slice(record);
    hex::encode(Sha256::digest(preimage))
}

/// Bounds-checked cursor over the wire bytes. Every read is length-checked.
struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], PulseError> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| codec_error("truncated"))?;
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], PulseError> {
        Ok(self
            .take(N)?
            .try_into()
            .expect("take returns exactly N bytes"))
    }
    fn u8(&mut self) -> Result<u8, PulseError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, PulseError> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32, PulseError> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn u64(&mut self) -> Result<u64, PulseError> {
        Ok(u64::from_le_bytes(self.array()?))
    }
}

/// Decodes canonical `TxV3Bin` wire bytes.
///
/// Order (D8): header and counts, exact total length, then records. Unknown tags,
/// duplicate outpoints, zero commitments and any length other than the exact one
/// are rejected. The returned transaction's `txid` field is empty: identities depend
/// on the chain binding and are computed by the caller.
pub fn decode_transaction_v3_bin(bytes: &[u8]) -> Result<Transaction, PulseError> {
    if bytes.len() > max_transaction_v3_bin_len() {
        return Err(codec_error("exceeds maximum transaction size"));
    }
    let mut r = Reader { bytes, pos: 0 };
    let version = r.u32()?;
    if version != TRANSACTION_VERSION_V3 {
        return Err(codec_error(format!(
            "version must be {TRANSACTION_VERSION_V3}, got {version}"
        )));
    }
    let input_count = usize::from(r.u16()?);
    if input_count == 0 || input_count > usize::from(MAX_INPUTS_V3_BIN) {
        return Err(codec_error(format!(
            "input count {input_count} outside 1..={MAX_INPUTS_V3_BIN}"
        )));
    }
    let output_count_at = HEADER_BYTES + input_count * INPUT_RECORD_BYTES;
    let output_count = match bytes.get(output_count_at..output_count_at + 2) {
        Some(b) => usize::from(u16::from_le_bytes([b[0], b[1]])),
        None => return Err(codec_error("truncated")),
    };
    check_counts(input_count, output_count)?;
    let expected = transaction_v3_bin_len(input_count, output_count).expect("counts checked above");
    if bytes.len() != expected {
        return Err(codec_error(format!(
            "length {} does not match exact size {expected}",
            bytes.len()
        )));
    }

    let mut seen = HashSet::with_capacity(input_count);
    let mut inputs = Vec::with_capacity(input_count);
    for _ in 0..input_count {
        let prev_txid: [u8; TXID_BYTES] = r.array()?;
        let prev_index = r.u32()?;
        let suite = r.u8()?;
        if suite != AUTH_SUITE_HYBRID_ED25519_ML_DSA_65_V1 {
            return Err(codec_error(format!("unknown auth_suite 0x{suite:02x}")));
        }
        if !seen.insert((prev_txid, prev_index)) {
            return Err(codec_error("duplicate previous outpoint"));
        }
        let ed_public = r.take(ED25519_PUBLIC_KEY_BYTES)?;
        let ml_public = r.take(ML_DSA_65_PUBLIC_KEY_BYTES)?;
        let ed_signature = r.take(ED25519_SIGNATURE_BYTES)?;
        let ml_signature = r.take(ML_DSA_65_SIGNATURE_BYTES)?;
        inputs.push(TxInput {
            previous_output: OutPoint {
                txid: hex::encode(prev_txid),
                index: prev_index,
            },
            public_key: encode_hybrid_public_key_v1(ed_public, ml_public)?,
            signature: encode_hybrid_signature_v1(ed_signature, ml_signature)?,
        });
    }

    let _ = r.u16()?; // output_count, already validated above
    let mut outputs = Vec::with_capacity(output_count);
    for _ in 0..output_count {
        let kind = r.u8()?;
        if kind != ADDRESS_KIND_PULSEQ_V0 {
            return Err(codec_error(format!("unknown address_kind 0x{kind:02x}")));
        }
        let commitment: [u8; COMMITMENT_BYTES] = r.array()?;
        if commitment == [0u8; COMMITMENT_BYTES] {
            return Err(codec_error("zero output commitment"));
        }
        outputs.push(TxOutput {
            address: pq_address_from_commitment_v1(&commitment),
            amount: r.u64()?,
        });
    }
    let fee = r.u64()?;
    let nonce = r.u64()?;
    debug_assert_eq!(r.pos, bytes.len());

    Ok(Transaction {
        txid: String::new(),
        version,
        inputs,
        outputs,
        fee,
        nonce,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(byte: u8) -> String {
        pq_address_from_commitment_v1(&[byte; COMMITMENT_BYTES])
    }

    fn input(txid_byte: &str, index: u32, key_byte: u8) -> TxInput {
        TxInput {
            previous_output: OutPoint {
                txid: txid_byte.repeat(32),
                index,
            },
            public_key: encode_hybrid_public_key_v1(
                &[key_byte; ED25519_PUBLIC_KEY_BYTES],
                &[key_byte.wrapping_add(1); ML_DSA_65_PUBLIC_KEY_BYTES],
            )
            .unwrap(),
            signature: encode_hybrid_signature_v1(
                &[key_byte.wrapping_add(2); ED25519_SIGNATURE_BYTES],
                &[key_byte.wrapping_add(3); ML_DSA_65_SIGNATURE_BYTES],
            )
            .unwrap(),
        }
    }

    /// 1 input, 2 outputs. Keys and signatures are placeholder bytes: the codec does
    /// not verify signatures (that is `verify_transaction_authorization_v3`).
    fn sample() -> Transaction {
        Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: vec![input("11", 2, 0x20)],
            outputs: vec![
                TxOutput {
                    address: address(0x44),
                    amount: 42,
                },
                TxOutput {
                    address: address(0x55),
                    amount: 7,
                },
            ],
            fee: 3,
            nonce: 9,
        }
    }

    fn binding() -> ChainBindingV3 {
        ChainBindingV3::new("pulsedag-testnet-v3", [0xab; GENESIS_HASH_BYTES_V3]).unwrap()
    }

    fn assert_codec_error(result: Result<Transaction, PulseError>, expected: &str) {
        match result {
            Err(PulseError::InvalidTransaction(message)) => {
                assert!(message.contains(expected), "unexpected error: {message}")
            }
            other => panic!("expected error containing {expected:?}, got {other:?}"),
        }
    }

    #[test]
    fn record_sizes_match_the_specification() {
        assert_eq!(INPUT_RECORD_BYTES, 5_394);
        assert_eq!(OUTPUT_RECORD_BYTES, 41);
        assert_eq!(transaction_v3_bin_len(1, 2), Some(5_500));
    }

    #[test]
    fn round_trip_is_exact_in_both_directions() {
        let tx = sample();
        let wire = encode_transaction_v3_bin(&tx).unwrap();
        assert_eq!(Some(wire.len()), transaction_v3_bin_len(1, 2));
        let decoded = decode_transaction_v3_bin(&wire).unwrap();
        // `Transaction` has no PartialEq; Debug covers every field.
        assert_eq!(format!("{decoded:?}"), format!("{tx:?}"));
        assert_eq!(encode_transaction_v3_bin(&decoded).unwrap(), wire);
    }

    fn reward_claim() -> Transaction {
        Transaction {
            txid: String::new(),
            version: TRANSACTION_VERSION_V3,
            inputs: Vec::new(),
            outputs: vec![TxOutput {
                address: address(0x44),
                amount: 0,
            }],
            fee: 0,
            nonce: 9,
        }
    }

    #[test]
    fn reward_record_is_65_bytes_round_trips_and_has_its_own_domain() {
        assert_eq!(REWARD_CLAIM_V3_BIN_BYTES, 65);
        let claim = reward_claim();
        let record = encode_reward_claim_v3_bin(&claim).unwrap();
        assert_eq!(&record[4..6], &[0, 0], "recognizable by input_count = 0");
        let decoded = decode_reward_claim_v3_bin(&record).unwrap();
        assert_eq!(format!("{decoded:?}"), format!("{claim:?}"));

        let id = compute_reward_claim_id_v3_bin(&claim, &binding()).unwrap();
        let mut preimage = Vec::new();
        put_binding(&mut preimage, b"PulseDAG:reward-claim:v3:bin1", &binding());
        preimage.extend_from_slice(&record);
        assert_eq!(id, hex::encode(Sha256::digest(&preimage)));
        let other =
            ChainBindingV3::new("pulsedag-testnet-v3", [0xcd; GENESIS_HASH_BYTES_V3]).unwrap();
        assert_ne!(id, compute_reward_claim_id_v3_bin(&claim, &other).unwrap());
    }

    // Independent golden generated with Python stdlib struct.pack and hashlib
    // from the wire specification, without calling the Rust codec.
    #[test]
    fn reward_record_matches_independent_golden() {
        let wire = concat!(
            "030000000000010001",
            "4444444444444444444444444444444444444444444444444444444444444444",
            "000000000000000000000000000000000900000000000000"
        );
        let claim = reward_claim();
        let record = encode_reward_claim_v3_bin(&claim).unwrap();
        assert_eq!(hex::encode(record), wire);
        let decoded = decode_reward_claim_v3_bin(&hex::decode(wire).unwrap()).unwrap();
        assert_eq!(
            compute_reward_claim_id_v3_bin(&decoded, &binding()).unwrap(),
            "f2d255b44d14c93e10aa0cb56a610b95c43601c6656acb16bbb7beb37627e07a"
        );
        let other =
            ChainBindingV3::new("pulsedag-testnet-v3", [0xcd; GENESIS_HASH_BYTES_V3]).unwrap();
        assert_eq!(
            compute_reward_claim_id_v3_bin(&decoded, &other).unwrap(),
            "d5d8ffbb9aff64a1858bacaf577ea7796b45e8d4a2ae938df233f47b51fe0f28"
        );
    }

    #[test]
    fn spend_and_reward_parsers_never_accept_each_other() {
        let record = encode_reward_claim_v3_bin(&reward_claim()).unwrap();
        assert_codec_error(decode_transaction_v3_bin(&record), "input count 0");
        assert!(encode_transaction_v3_bin(&reward_claim()).is_err());
        assert!(compute_txid_v3_bin(&reward_claim(), &binding()).is_err());

        let wire = encode_transaction_v3_bin(&sample()).unwrap();
        assert!(decode_reward_claim_v3_bin(&wire).is_err());
        assert!(encode_reward_claim_v3_bin(&sample()).is_err());
    }

    #[test]
    fn reward_record_rejects_every_non_canonical_field() {
        let record = encode_reward_claim_v3_bin(&reward_claim()).unwrap();
        let reject = |offset: usize, value: u8, expected: &str| {
            let mut r = record;
            r[offset] = value;
            match decode_reward_claim_v3_bin(&r) {
                Err(PulseError::InvalidTransaction(m)) => assert!(m.contains(expected), "{m}"),
                other => panic!("offset {offset}: {other:?}"),
            }
        };
        reject(0, 2, "header"); // version
        reject(4, 1, "header"); // input_count
        reject(6, 2, "header"); // output_count
        reject(8, 0x02, "address_kind");
        reject(41, 1, "amount"); // amount
        reject(49, 1, "amount"); // fee
        let mut zero = record;
        zero[9..41].fill(0);
        assert!(decode_reward_claim_v3_bin(&zero).is_err());
        assert!(decode_reward_claim_v3_bin(&record[..64]).is_err());
        let mut longer = record.to_vec();
        longer.push(0);
        assert!(decode_reward_claim_v3_bin(&longer).is_err());

        for mutate in [
            |t: &mut Transaction| t.outputs[0].amount = 1,
            |t: &mut Transaction| t.fee = 1,
            |t: &mut Transaction| t.outputs.push(t.outputs[0].clone()),
            |t: &mut Transaction| t.outputs[0].address = format!("pulse1{}", "ab".repeat(20)),
            |t: &mut Transaction| t.version = 2,
        ] {
            let mut claim = reward_claim();
            mutate(&mut claim);
            assert!(encode_reward_claim_v3_bin(&claim).is_err());
        }
    }

    #[test]
    fn size_helper_is_checked() {
        assert_eq!(transaction_v3_bin_len(0, 1), None);
        assert_eq!(transaction_v3_bin_len(1, 0), None);
        assert_eq!(
            transaction_v3_bin_len(usize::from(MAX_INPUTS_V3_BIN) + 1, 1),
            None
        );
        assert_eq!(transaction_v3_bin_len(usize::MAX, usize::MAX), None);
    }

    #[test]
    fn ids_are_bound_and_txid_ignores_signatures() {
        let tx = sample();
        let mut resigned = tx.clone();
        resigned.inputs[0] = TxInput {
            signature: encode_hybrid_signature_v1(
                &[0x77; ED25519_SIGNATURE_BYTES],
                &[0x78; ML_DSA_65_SIGNATURE_BYTES],
            )
            .unwrap(),
            ..resigned.inputs[0].clone()
        };
        assert_eq!(
            compute_txid_v3_bin(&tx, &binding()).unwrap(),
            compute_txid_v3_bin(&resigned, &binding()).unwrap()
        );
        assert_ne!(
            compute_wtxid_v3_bin(&tx, &binding()).unwrap(),
            compute_wtxid_v3_bin(&resigned, &binding()).unwrap()
        );
        let other =
            ChainBindingV3::new("pulsedag-testnet-v3", [0xcd; GENESIS_HASH_BYTES_V3]).unwrap();
        assert_ne!(
            compute_txid_v3_bin(&tx, &binding()).unwrap(),
            compute_txid_v3_bin(&tx, &other).unwrap()
        );
        assert_ne!(
            compute_wtxid_v3_bin(&tx, &binding()).unwrap(),
            compute_wtxid_v3_bin(&tx, &other).unwrap()
        );
    }

    #[test]
    fn decoder_rejects_every_malformed_form() {
        let wire = encode_transaction_v3_bin(&sample()).unwrap();
        let input_at = HEADER_BYTES;
        let output_count_at = HEADER_BYTES + INPUT_RECORD_BYTES;
        let output_at = output_count_at + 2;

        let mut w = wire.clone();
        w[0] = 2;
        assert_codec_error(decode_transaction_v3_bin(&w), "version");

        let mut w = wire.clone();
        w[4..6].copy_from_slice(&0u16.to_le_bytes());
        assert_codec_error(decode_transaction_v3_bin(&w), "input count 0");

        let mut w = wire.clone();
        w[4..6].copy_from_slice(&(MAX_INPUTS_V3_BIN + 1).to_le_bytes());
        assert_codec_error(decode_transaction_v3_bin(&w), "input count");

        let mut w = wire.clone();
        w[output_count_at..output_count_at + 2].copy_from_slice(&0u16.to_le_bytes());
        assert_codec_error(decode_transaction_v3_bin(&w), "output count 0");

        assert_codec_error(decode_transaction_v3_bin(&wire[..wire.len() - 1]), "length");
        let mut longer = wire.clone();
        longer.push(0);
        assert_codec_error(decode_transaction_v3_bin(&longer), "length");

        let mut w = wire.clone();
        w[input_at + TXID_BYTES + 4] = 0x02;
        assert_codec_error(decode_transaction_v3_bin(&w), "auth_suite");

        let mut w = wire.clone();
        w[output_at] = 0x00;
        assert_codec_error(decode_transaction_v3_bin(&w), "address_kind");

        let mut w = wire.clone();
        w[output_at + 1..output_at + 1 + COMMITMENT_BYTES].fill(0);
        assert_codec_error(decode_transaction_v3_bin(&w), "zero output commitment");

        assert_codec_error(decode_transaction_v3_bin(&[]), "truncated");
        assert_codec_error(decode_transaction_v3_bin(&wire[..5]), "truncated");
        assert_codec_error(
            decode_transaction_v3_bin(&vec![0u8; max_transaction_v3_bin_len() + 1]),
            "maximum",
        );
    }

    #[test]
    fn duplicate_outpoints_are_rejected_on_both_sides() {
        let mut tx = sample();
        tx.inputs.push(input("11", 2, 0x30));
        assert!(encode_transaction_v3_bin(&tx).is_err());

        tx.inputs[1].previous_output.index = 3;
        let mut wire = encode_transaction_v3_bin(&tx).unwrap();
        // Rewrite the second input's prev_index to collide with the first.
        let second = HEADER_BYTES + INPUT_RECORD_BYTES + TXID_BYTES;
        wire[second..second + 4].copy_from_slice(&2u32.to_le_bytes());
        assert_codec_error(decode_transaction_v3_bin(&wire), "duplicate");
    }

    #[test]
    fn encoder_rejects_non_canonical_transactions() {
        let mut tx = sample();
        tx.outputs[0].address = format!("pulse1{}", "ab".repeat(20));
        assert!(encode_transaction_v3_bin(&tx).is_err(), "classical output");

        let mut tx = sample();
        tx.outputs[0].address = tx.outputs[0].address.to_ascii_uppercase();
        assert!(encode_transaction_v3_bin(&tx).is_err(), "uppercase address");

        let mut tx = sample();
        tx.inputs[0].previous_output.txid = "AB".repeat(32);
        assert!(encode_transaction_v3_bin(&tx).is_err(), "uppercase txid");

        let mut tx = sample();
        tx.version = 2;
        assert!(encode_transaction_v3_bin(&tx).is_err(), "version");

        let mut tx = sample();
        tx.outputs.clear();
        assert!(encode_transaction_v3_bin(&tx).is_err(), "no outputs");

        let mut tx = sample();
        tx.inputs[0].signature = "pqc1:00:00".into();
        assert!(
            encode_transaction_v3_bin(&tx).is_err(),
            "malformed signature"
        );
    }

    #[test]
    fn truncations_and_random_bytes_never_panic() {
        let wire = encode_transaction_v3_bin(&sample()).unwrap();
        for len in 0..wire.len() {
            assert!(
                decode_transaction_v3_bin(&wire[..len]).is_err(),
                "prefix {len}"
            );
        }
        let mut state: u64 = 0x1608_d8d8_c0de_0001;
        for _ in 0..2_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let len = (state % 6_000) as usize;
            let bytes: Vec<u8> = (0..len)
                .map(|i| (state.rotate_left((i % 64) as u32) >> 3) as u8)
                .collect();
            let _ = decode_transaction_v3_bin(&bytes);
        }
    }

    /// Regression vector. Values from an independent Python re-encoding of the D8
    /// layout (docs/PQ04_CANONICAL_V3_AUTHORIZATION.md); same author, so this pins
    /// the bytes but is not third-party evidence.
    #[test]
    fn golden_d8_vector() {
        let tx = sample();
        let wire = encode_transaction_v3_bin(&tx).unwrap();
        let signing = signing_message_v3_bin(&tx, &binding()).unwrap();
        assert_eq!(hex::encode(Sha256::digest(&wire)), GOLDEN_WIRE_SHA256);
        assert_eq!(signing.len(), GOLDEN_SIGNING_LEN);
        assert_eq!(compute_txid_v3_bin(&tx, &binding()).unwrap(), GOLDEN_TXID);
        assert_eq!(compute_wtxid_v3_bin(&tx, &binding()).unwrap(), GOLDEN_WTXID);
    }

    /// PQ-04 D9 golden: the fixed 100-byte signature message for the D8 golden
    /// sample. Values from an independent Python stdlib computation
    /// (`scripts/pq04_d9_signature_message_golden.py`, docs §2.2); txid unchanged.
    #[test]
    fn golden_d9_signature_message() {
        let tx = sample();
        let message = signature_message_v3_bin(&tx, &binding()).unwrap();
        assert_eq!(hex::encode(message), GOLDEN_D9_MESSAGE);
        assert_eq!(compute_txid_v3_bin(&tx, &binding()).unwrap(), GOLDEN_TXID);
        let other =
            ChainBindingV3::new("pulsedag-testnet-v3", [0xcd; GENESIS_HASH_BYTES_V3]).unwrap();
        assert_eq!(
            hex::encode(Sha256::digest(
                signature_message_v3_bin(&tx, &other).unwrap()
            )),
            "aab77b4cfd686969b824040aba2c9c1c419732e151317fab17229cc04540ded2"
        );
    }

    /// PQ-04 D9: the signed message has the same length for any input count, while
    /// the identity preimage grows with the inputs (it carries every public key).
    #[test]
    fn d9_message_length_is_independent_of_input_count() {
        let mut lengths = Vec::new();
        for inputs in [1usize, 2, usize::from(MAX_INPUTS_V3_BIN)] {
            let mut tx = sample();
            let template = tx.inputs[0].clone();
            tx.inputs = (0..inputs)
                .map(|i| {
                    let mut input = template.clone();
                    input.previous_output.txid = format!("{:064x}", i + 1);
                    input
                })
                .collect();
            let message = signature_message_v3_bin(&tx, &binding()).unwrap();
            assert_eq!(message.len(), SIGNATURE_MESSAGE_V3_BYTES);
            lengths.push(signing_message_v3_bin(&tx, &binding()).unwrap().len());
        }
        assert!(lengths.windows(2).all(|w| w[0] < w[1]));
        assert!(
            lengths[2] > 120 * 1024,
            "64-input identity preimage: {lengths:?}"
        );
    }

    const GOLDEN_D9_MESSAGE: &str = concat!(
        "2000000050756c73654441473a74782d7369673a76333a62696e313a736861332d353132",
        "fcc3693e081609171906c316e260618d44d622ae0fcc89fb6a398e362877354c",
        "56db1c08356670d8f70539e7ca55fc0fa0c79d95e39636a74bd03de878882553"
    );

    const GOLDEN_WIRE_SHA256: &str =
        "f12d980c431ba413edad43bc54a32a951ba685c6296aa4e7cb457410b1c5f51a";
    const GOLDEN_SIGNING_LEN: usize = 2_214;
    const GOLDEN_TXID: &str = "b6d3e2cebb7218a6568eeed4d5130497e77b987daf38556d2350e84345c93bdd";
    const GOLDEN_WTXID: &str = "c2ae95db157ca90071b799015440d7b72c7acb8373d70fb37556b4c303692513";
}
