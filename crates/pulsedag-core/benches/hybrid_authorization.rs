//! PQ-10 evidence (#1601): cost of hybrid v3 authorization and of invalid signatures.
//!
//! Run with:
//!   cargo bench -p pulsedag-core --bench hybrid_authorization
//!
//! Measures the consensus verifier only (no signing in the timed loops):
//! - primitives: Ed25519 `verify_strict`, ML-DSA-65 verify, hybrid AND;
//! - invalid signatures: a bad Ed25519 component exits before ML-DSA (PQ-04 D6),
//!   while a valid Ed25519 component with a bad ML-DSA component pays both;
//! - whole transactions at 1, 16 and 64 inputs (the provisional D8 cap): D8
//!   decode and `verify_transaction_authorization_v3`, valid and worst-case invalid;
//! - hybrid verification against message length: the PQ-04 D9 100-byte signature
//!   message versus the pre-D9 direct identity preimages (which grew with inputs).
//!
//! - block-level aggregates (PQ-10 budget input): 128/256/512 hybrid
//!   authorizations packed in 64-input transactions or spread over 1-input
//!   transactions, including an invalid final signature, plus a 1-input,
//!   256-output transaction (worst output count per D8 caps).
//!
//! Spend admission checks UTXO ownership (address commitment of the input key)
//! and value before any signature, so forcing the expensive invalid path needs
//! keys that commit to UTXOs the attacker actually holds. Limits and fees are
//! decided in PQ-10; this bench only supplies measurements. No network,
//! monetary mining or contracts are involved.

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use pulsedag_core::{
    compute_txid_v3, encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
    hybrid_authorization::{verify_hybrid, HybridAuthSignature, HYBRID_AUTH_FIPS_CONTEXT},
    ml_dsa_65, pq_address_from_commitment_v1, signing_message_v3,
    tx_v3_bin::{
        decode_transaction_v3_bin, encode_transaction_v3_bin, signing_message_v3_bin,
        MAX_INPUTS_V3_BIN,
    },
    types::{OutPoint, Transaction, TxInput, TxOutput},
    verify_transaction_authorization_v3, ChainBindingV3, TRANSACTION_VERSION_V3,
};

const MESSAGE: &[u8] = b"PulseDAG PQ-10 hybrid verification bench message";

struct Signer3 {
    ed: SigningKey,
    ml_public: [u8; ml_dsa_65::PUBLIC_KEY_BYTES],
    ml_secret: Box<[u8; ml_dsa_65::SECRET_KEY_BYTES]>,
    envelope: String,
}

fn signer(seed: u8) -> Signer3 {
    let ed = SigningKey::from_bytes(&[seed; 32]);
    let (ml_public, ml_secret) = ml_dsa_65::keygen_from_seed(&[seed ^ 0x5a; 32]);
    let envelope = encode_hybrid_public_key_v1(&ed.verifying_key().to_bytes(), &ml_public)
        .expect("public-key envelope");
    Signer3 {
        ed,
        ml_public,
        ml_secret: Box::new(ml_secret),
        envelope,
    }
}

fn sign(k: &Signer3, message: &[u8]) -> HybridAuthSignature {
    HybridAuthSignature {
        ed25519: k.ed.sign(message).to_bytes(),
        ml_dsa_65: ml_dsa_65::sign_with_rnd(
            &k.ml_secret[..],
            &[7u8; 32],
            message,
            HYBRID_AUTH_FIPS_CONTEXT,
        )
        .expect("ml-dsa sign")
        .to_vec(),
    }
}

fn corrupt_ml(signature: &HybridAuthSignature) -> HybridAuthSignature {
    let mut bad = signature.clone();
    let last = bad.ml_dsa_65.len() - 1;
    bad.ml_dsa_65[last / 2] ^= 0x01;
    bad
}

fn corrupt_ed(signature: &HybridAuthSignature) -> HybridAuthSignature {
    let mut bad = signature.clone();
    bad.ed25519[40] ^= 0x01;
    bad
}

fn binding() -> ChainBindingV3 {
    ChainBindingV3::new("pulsedag-pq10-bench", [0xab; 32]).expect("binding")
}

/// A canonical v3 spend with `inputs` inputs, each signed by its own key.
/// `bad_ml` leaves every Ed25519 component valid and breaks every ML-DSA one: the
/// most expensive invalid transaction (no early exit on any input).
fn transaction(keys: &[Signer3], bad_ml: bool) -> Transaction {
    spend(keys, 0, 1, 1, bad_ml)
}

/// General form: inputs spend distinct outpoints starting at `first_outpoint`,
/// with `outputs` canonical `pulseq1` outputs and the given nonce.
fn spend(
    keys: &[Signer3],
    first_outpoint: usize,
    outputs: usize,
    nonce: u64,
    bad_ml: bool,
) -> Transaction {
    let binding = binding();
    let mut tx = Transaction {
        txid: String::new(),
        version: TRANSACTION_VERSION_V3,
        inputs: keys
            .iter()
            .enumerate()
            .map(|(i, k)| TxInput {
                previous_output: OutPoint {
                    txid: format!("{:064x}", first_outpoint + i + 1),
                    index: 0,
                },
                public_key: k.envelope.clone(),
                signature: String::new(),
            })
            .collect(),
        outputs: (0..outputs)
            .map(|o| TxOutput {
                address: pq_address_from_commitment_v1(&[(o % 251) as u8 + 1; 32]),
                amount: 1_000,
            })
            .collect(),
        fee: 10,
        nonce,
    };
    let message = signing_message_v3(&tx, &binding).expect("signing message");
    for (input, k) in tx.inputs.iter_mut().zip(keys) {
        let mut signature = sign(k, &message);
        if bad_ml {
            signature = corrupt_ml(&signature);
        }
        input.signature = encode_hybrid_signature_v1(&signature.ed25519, &signature.ml_dsa_65)
            .expect("signature envelope");
    }
    tx.txid = compute_txid_v3(&tx, &binding).expect("txid");
    tx
}

fn bench_primitives(c: &mut Criterion) {
    let k = signer(3);
    let ed_public = k.ed.verifying_key().to_bytes();
    let good = sign(&k, MESSAGE);
    assert!(verify_hybrid(&ed_public, &k.ml_public, MESSAGE, &good));
    let bad_ed = corrupt_ed(&good);
    let bad_ml = corrupt_ml(&good);
    assert!(!verify_hybrid(&ed_public, &k.ml_public, MESSAGE, &bad_ed));
    assert!(!verify_hybrid(&ed_public, &k.ml_public, MESSAGE, &bad_ml));

    let mut group = c.benchmark_group("pq10_hybrid_primitives");
    let vk = VerifyingKey::from_bytes(&ed_public).expect("ed key");
    let ed_sig = Signature::from_bytes(&good.ed25519);
    group.bench_function("ed25519_verify_strict_valid", |b| {
        b.iter(|| black_box(vk.verify_strict(black_box(MESSAGE), &ed_sig).is_ok()))
    });
    group.bench_function("ml_dsa_65_verify_valid", |b| {
        b.iter(|| {
            black_box(ml_dsa_65::verify(
                &k.ml_public,
                black_box(MESSAGE),
                HYBRID_AUTH_FIPS_CONTEXT,
                &good.ml_dsa_65,
            ))
        })
    });
    group.bench_function("hybrid_valid", |b| {
        b.iter(|| black_box(verify_hybrid(&ed_public, &k.ml_public, MESSAGE, &good)))
    });
    // Cheap rejection: Ed25519 fails first and ML-DSA is skipped (D6).
    group.bench_function("hybrid_invalid_ed25519_early_exit", |b| {
        b.iter(|| black_box(verify_hybrid(&ed_public, &k.ml_public, MESSAGE, &bad_ed)))
    });
    // Expensive rejection: valid Ed25519, invalid ML-DSA, both verified.
    group.bench_function("hybrid_invalid_ml_dsa_full_cost", |b| {
        b.iter(|| black_box(verify_hybrid(&ed_public, &k.ml_public, MESSAGE, &bad_ml)))
    });
    group.finish();
}

fn bench_transactions(c: &mut Criterion) {
    let binding = binding();
    let max_inputs = usize::from(MAX_INPUTS_V3_BIN);
    let keys: Vec<Signer3> = (0..max_inputs).map(|i| signer(i as u8 + 1)).collect();

    let mut group = c.benchmark_group("pq10_hybrid_transaction");
    group.sample_size(20);
    for inputs in [1usize, 16, max_inputs] {
        let valid = transaction(&keys[..inputs], false);
        let invalid = transaction(&keys[..inputs], true);
        verify_transaction_authorization_v3(&valid, &binding).expect("valid tx");
        assert!(verify_transaction_authorization_v3(&invalid, &binding).is_err());
        let wire = encode_transaction_v3_bin(&valid).expect("wire");
        group.throughput(Throughput::Bytes(wire.len() as u64));

        group.bench_with_input(BenchmarkId::new("d8_decode", inputs), &wire, |b, wire| {
            b.iter(|| black_box(decode_transaction_v3_bin(black_box(wire)).is_ok()))
        });
        group.bench_with_input(
            BenchmarkId::new("authorization_valid", inputs),
            &valid,
            |b, tx| {
                b.iter(|| {
                    black_box(verify_transaction_authorization_v3(black_box(tx), &binding).is_ok())
                })
            },
        );
        // Every ML-DSA component bad: rejected at input 0 after one full hybrid
        // check (the verifier stops at the first failing input).
        group.bench_with_input(
            BenchmarkId::new("authorization_invalid_first_input", inputs),
            &invalid,
            |b, tx| {
                b.iter(|| {
                    black_box(verify_transaction_authorization_v3(black_box(tx), &binding).is_err())
                })
            },
        );
        // Force the maximum invalid cost: all inputs valid except the last ML-DSA.
        let mut last_bad = valid.clone();
        if let Some(last) = last_bad.inputs.last_mut() {
            let message = signing_message_v3(&valid, &binding).expect("message");
            let bad = corrupt_ml(&sign(&keys[inputs - 1], &message));
            last.signature =
                encode_hybrid_signature_v1(&bad.ed25519, &bad.ml_dsa_65).expect("signature");
        }
        assert!(verify_transaction_authorization_v3(&last_bad, &binding).is_err());
        group.bench_with_input(
            BenchmarkId::new("authorization_invalid_last_input", inputs),
            &last_bad,
            |b, tx| {
                b.iter(|| {
                    black_box(verify_transaction_authorization_v3(black_box(tx), &binding).is_err())
                })
            },
        );
    }
    group.finish();
}

/// Hybrid verification cost against message length. Both components hash the whole
/// message (Ed25519: SHA-512; ML-DSA-65: SHAKE256 into mu). Before PQ-04 D9 every
/// input signed the full identity preimage, which carries every input's ML-DSA
/// public key (~2 KiB per input), so per-input cost grew with the input count and
/// the transaction total was quadratic. D9 signs a fixed 100-byte message; the
/// `pre_d9_preimage_*` cases keep the old cost visible for comparison.
fn bench_message_length(c: &mut Criterion) {
    let binding = binding();
    let max_inputs = usize::from(MAX_INPUTS_V3_BIN);
    let keys: Vec<Signer3> = (0..max_inputs).map(|i| signer(i as u8 + 1)).collect();
    let k = &keys[0];
    let ed_public = k.ed.verifying_key().to_bytes();

    let mut group = c.benchmark_group("pq10_hybrid_message_length");
    // The D9 message at 1 and 64 inputs (always 100 bytes) and the pre-D9 direct
    // identity preimages at 1, 16 and 64 inputs.
    let mut messages: Vec<(String, Vec<u8>)> = vec![("bytes_32".to_string(), vec![0x42; 32])];
    for inputs in [1usize, max_inputs] {
        let tx = transaction(&keys[..inputs], false);
        let message = signing_message_v3(&tx, &binding).expect("message");
        messages.push((
            format!("d9_message_{inputs}_inputs_{}_bytes", message.len()),
            message,
        ));
    }
    for inputs in [1usize, 16, max_inputs] {
        let tx = transaction(&keys[..inputs], false);
        let preimage = signing_message_v3_bin(&tx, &binding).expect("preimage");
        messages.push((
            format!("pre_d9_preimage_{inputs}_inputs_{}_bytes", preimage.len()),
            preimage,
        ));
    }
    for (label, message) in &messages {
        let signature = sign(k, message);
        assert!(verify_hybrid(&ed_public, &k.ml_public, message, &signature));
        group.throughput(Throughput::Bytes(message.len() as u64));
        group.bench_with_input(
            BenchmarkId::new("hybrid_valid", label),
            message,
            |b, message| {
                b.iter(|| {
                    black_box(verify_hybrid(
                        &ed_public,
                        &k.ml_public,
                        black_box(message),
                        &signature,
                    ))
                })
            },
        );
    }
    group.finish();
}

/// Distinct signers beyond the 255 that a `u8` seed allows.
fn signer_n(n: usize) -> Signer3 {
    let mut ed_seed = [0u8; 32];
    ed_seed[..8].copy_from_slice(&(n as u64 + 1).to_le_bytes());
    let ed = SigningKey::from_bytes(&ed_seed);
    let mut ml_seed = [0x5a; 32];
    ml_seed[..8].copy_from_slice(&(n as u64 + 1).to_le_bytes());
    let (ml_public, ml_secret) = ml_dsa_65::keygen_from_seed(&ml_seed);
    let envelope = encode_hybrid_public_key_v1(&ed.verifying_key().to_bytes(), &ml_public)
        .expect("public-key envelope");
    Signer3 {
        ed,
        ml_public,
        ml_secret: Box::new(ml_secret),
        envelope,
    }
}

/// Serial authorization of a block body, stopping at the first failure (as an
/// admission path would). Returns whether every transaction authorized.
fn authorize_body(body: &[Transaction], binding: &ChainBindingV3) -> bool {
    body.iter()
        .all(|tx| verify_transaction_authorization_v3(tx, binding).is_ok())
}

/// PQ-10 budget input: cost of authorizing whole bodies by aggregate hybrid
/// authorization count, independent of how inputs are spread over transactions.
fn bench_block_aggregates(c: &mut Criterion) {
    let binding = binding();
    let max_inputs = usize::from(MAX_INPUTS_V3_BIN);
    let keys: Vec<Signer3> = (0..512).map(signer_n).collect();

    let mut group = c.benchmark_group("pq10_hybrid_block_aggregate");
    group.sample_size(10);
    for authorizations in [128usize, 256, 512] {
        let packed: Vec<Transaction> = (0..authorizations / max_inputs)
            .map(|t| {
                let range = t * max_inputs..(t + 1) * max_inputs;
                spend(&keys[range], t * max_inputs, 1, t as u64 + 1, false)
            })
            .collect();
        let spread: Vec<Transaction> = (0..authorizations)
            .map(|t| spend(&keys[t..t + 1], t, 1, t as u64 + 1, false))
            .collect();
        assert!(authorize_body(&packed, &binding));
        assert!(authorize_body(&spread, &binding));

        // Worst invalid body: everything valid except the final ML-DSA component of
        // the final transaction, so all work is spent before rejection.
        let mut invalid = packed.clone();
        let last_tx = invalid.len() - 1;
        let message = signing_message_v3(&invalid[last_tx], &binding).expect("message");
        let bad = corrupt_ml(&sign(&keys[authorizations - 1], &message));
        if let Some(last) = invalid[last_tx].inputs.last_mut() {
            last.signature =
                encode_hybrid_signature_v1(&bad.ed25519, &bad.ml_dsa_65).expect("signature");
        }
        assert!(!authorize_body(&invalid, &binding));

        let input_bytes: usize = packed
            .iter()
            .map(|tx| encode_transaction_v3_bin(tx).expect("wire").len())
            .sum();
        group.throughput(Throughput::Bytes(input_bytes as u64));
        group.bench_with_input(
            BenchmarkId::new("packed_64_input_txs", authorizations),
            &packed,
            |b, body| b.iter(|| black_box(authorize_body(black_box(body), &binding))),
        );
        group.bench_with_input(
            BenchmarkId::new("spread_1_input_txs", authorizations),
            &spread,
            |b, body| b.iter(|| black_box(authorize_body(black_box(body), &binding))),
        );
        group.bench_with_input(
            BenchmarkId::new("packed_invalid_final_signature", authorizations),
            &invalid,
            |b, body| b.iter(|| black_box(authorize_body(black_box(body), &binding))),
        );
    }

    // Worst output count per transaction (provisional D8 cap): decode and authorize.
    let wide = spend(&keys[..1], 0, 256, 1, false);
    let wire = encode_transaction_v3_bin(&wide).expect("wire");
    group.throughput(Throughput::Bytes(wire.len() as u64));
    group.bench_with_input(
        BenchmarkId::new("one_input_256_outputs_decode", wire.len()),
        &wire,
        |b, wire| b.iter(|| black_box(decode_transaction_v3_bin(black_box(wire)).is_ok())),
    );
    group.bench_with_input(
        BenchmarkId::new("one_input_256_outputs_authorize", wire.len()),
        &wide,
        |b, tx| {
            b.iter(|| {
                black_box(verify_transaction_authorization_v3(black_box(tx), &binding).is_ok())
            })
        },
    );
    group.finish();
}

criterion_group!(
    benches,
    bench_primitives,
    bench_transactions,
    bench_message_length,
    bench_block_aggregates
);
criterion_main!(benches);
