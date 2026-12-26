//! Test-only hybrid GD-08 corpus, its negative cases and the JSON export
//! compared in CI with `scripts/native_v3_gd08_utxo_accounting_oracle.py`.

use super::*;
use crate::{
    block_envelope_v3::inspect_dormant_native_hybrid_witness_root_v3,
    genesis_v3::dormant_native_genesis_envelope_v3_ns,
    header_v3::compute_block_hash_v3,
    hybrid_authorization::sign_hybrid,
    ml_dsa_65,
    pow_v3::evaluate_v3_header_pow,
    pqc::{
        address_from_hybrid_public_key_v1, encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
        pq_address_from_commitment_v1,
    },
    protocol::BLOCK_HEADER_VERSION_V3,
    tx_v3::{compute_txid_v3, signing_message_v3, TRANSACTION_VERSION_V3},
    tx_v3_bin::compute_reward_claim_id_v3_bin,
    types::{TxInput, TxOutput},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const CHAIN: &str = "native-gd08-hybrid-ordinary-test-only";
const NS: u64 = 1_800_000_000_500_000_000;
const BITS: u32 = 0x207f_ffff;
/// Trial K for this fixture only; not an approved network constant.
const K: usize = 1;
const FIXTURE_VERSION: &str = "gd08-hybrid-ordinary-corpus-v1";
const POW_IDENTITY: &str =
    "native-v3 dormant fixture KHeavyHash header PoW (PROVISIONAL, pending #1628)";
const AUTHORIZATION: &str =
    "Ed25519 verify_strict AND ML-DSA-65, PQ-04 D6/D8/D9; no classical fallback";
const OPENING_PRECONDITION: &str = "Opening rows are caller-asserted mature and spendable at \
    the candidate's monetary position; rewards, claims and maturity are excluded and the \
    root covers the ordinary-spend prefix only.";

const ALL: DormantGd08OrdinaryHypothesisV3 = DormantGd08OrdinaryHypothesisV3::AllEnvelopes;
const ELIGIBLE: DormantGd08OrdinaryHypothesisV3 = DormantGd08OrdinaryHypothesisV3::EligibleOnly;

fn budget() -> DormantNativeHybridBodyBudgetV3 {
    DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS
}

struct Signer {
    ed25519: [u8; 32],
    ml_dsa_65: Box<[u8; ml_dsa_65::SECRET_KEY_BYTES]>,
    public_key: String,
    address: String,
}

fn signer(seed: u8) -> Signer {
    let ed_public = ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
        .verifying_key()
        .to_bytes();
    let (ml_public, ml_secret) = ml_dsa_65::keygen_from_seed(&[seed ^ 0x5a; 32]);
    let public_key = encode_hybrid_public_key_v1(&ed_public, &ml_public).unwrap();
    let address = address_from_hybrid_public_key_v1(&public_key).unwrap();
    Signer {
        ed25519: [seed; 32],
        ml_dsa_65: Box::new(ml_secret),
        public_key,
        address,
    }
}

/// Frozen genesis and the binding derived from its own hash.
fn genesis() -> (BlockEnvelopeV3, ChainBindingV3) {
    let genesis = dormant_native_genesis_envelope_v3_ns(CHAIN, NS).unwrap();
    let hash: [u8; 32] = hex::decode(&genesis.hash).unwrap().try_into().unwrap();
    (genesis, ChainBindingV3::new(CHAIN, hash).unwrap())
}

fn opening_row(tag: u8, owner: &Signer, amount: u64) -> Utxo {
    let outpoint = OutPoint {
        txid: format!("{tag:02x}").repeat(32),
        index: 0,
    };
    Utxo {
        outpoint,
        address: owner.address.clone(),
        amount,
        coinbase: false,
        height: 0,
    }
}

/// Output 0 of `tx`, as it becomes live at `height`.
fn coin(tx: &Transaction, height: u64) -> Utxo {
    Utxo {
        outpoint: OutPoint {
            txid: tx.txid.clone(),
            index: 0,
        },
        address: tx.outputs[0].address.clone(),
        amount: tx.outputs[0].amount,
        coinbase: false,
        height,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tamper {
    None,
    Ed25519Component,
    MlDsaComponent,
    WrongChainSignature,
    /// Both components valid, but over the D9 message of a foreign genesis.
    WrongGenesisSignature,
    /// Valid Ed25519 for a foreign chain beside a valid local ML-DSA-65.
    ForeignChainEd25519,
    /// Valid local Ed25519 beside a valid ML-DSA-65 for a foreign genesis.
    ForeignGenesisMlDsa,
    DuplicateInput,
    RepeatedTransaction,
}

/// Every tamper whose components are well-formed signatures over some D9
/// message but not over the local (chain, genesis) message for both.
const BINDING_TAMPERS: [Tamper; 6] = [
    Tamper::Ed25519Component,
    Tamper::MlDsaComponent,
    Tamper::WrongChainSignature,
    Tamper::WrongGenesisSignature,
    Tamper::ForeignChainEd25519,
    Tamper::ForeignGenesisMlDsa,
];

/// A hybrid spend of `inputs` paying everything but `fee` to `to`. Signature
/// tampers re-mine a valid witness commitment, so only authorization fails.
fn spend(
    binding: &ChainBindingV3,
    inputs: &[(&Utxo, &Signer)],
    to: &Signer,
    fee: u64,
    nonce: u64,
    tamper: Tamper,
) -> Transaction {
    let total: u64 = inputs.iter().map(|(coin, _)| coin.amount).sum();
    let mut tx = Transaction {
        txid: String::new(),
        version: TRANSACTION_VERSION_V3,
        inputs: inputs
            .iter()
            .map(|(coin, owner)| TxInput {
                previous_output: coin.outpoint.clone(),
                public_key: owner.public_key.clone(),
                signature: String::new(),
            })
            .collect(),
        outputs: vec![TxOutput {
            address: to.address.clone(),
            amount: total - fee,
        }],
        fee,
        nonce,
    };
    let wrong_chain = ChainBindingV3::new("another-chain", *binding.genesis_hash()).unwrap();
    let wrong_genesis = ChainBindingV3::new(binding.chain_id(), [0x77; 32]).unwrap();
    assert_ne!(wrong_genesis.genesis_hash(), binding.genesis_hash());
    // (Ed25519 message binding, ML-DSA-65 message binding).
    let (ed_binding, ml_binding) = match tamper {
        Tamper::WrongChainSignature => (&wrong_chain, &wrong_chain),
        Tamper::WrongGenesisSignature => (&wrong_genesis, &wrong_genesis),
        Tamper::ForeignChainEd25519 => (&wrong_chain, binding),
        Tamper::ForeignGenesisMlDsa => (binding, &wrong_genesis),
        _ => (binding, binding),
    };
    let ed_message = signing_message_v3(&tx, ed_binding).unwrap();
    let ml_message = signing_message_v3(&tx, ml_binding).unwrap();
    for (input, (_, owner)) in tx.inputs.iter_mut().zip(inputs) {
        let mut signature = sign_hybrid(&owner.ed25519, &owner.ml_dsa_65[..], &ed_message).unwrap();
        signature.ml_dsa_65 = sign_hybrid(&owner.ed25519, &owner.ml_dsa_65[..], &ml_message)
            .unwrap()
            .ml_dsa_65;
        match tamper {
            Tamper::Ed25519Component => signature.ed25519[0] ^= 1,
            Tamper::MlDsaComponent => signature.ml_dsa_65[0] ^= 1,
            _ => {}
        }
        input.signature =
            encode_hybrid_signature_v1(&signature.ed25519, &signature.ml_dsa_65).unwrap();
    }
    tx.txid = compute_txid_v3(&tx, binding).unwrap();
    tx
}

fn claim_for(binding: &ChainBindingV3, claim_nonce: u64) -> Transaction {
    let mut claim = Transaction {
        txid: String::new(),
        version: TRANSACTION_VERSION_V3,
        inputs: vec![],
        outputs: vec![TxOutput {
            address: pq_address_from_commitment_v1(&[0x22; 32]),
            amount: 0,
        }],
        fee: 0,
        nonce: claim_nonce,
    };
    claim.txid = compute_reward_claim_id_v3_bin(&claim, binding).unwrap();
    claim
}

fn mine(
    binding: &ChainBindingV3,
    mut parents: Vec<BlockId>,
    height: u64,
    blue_score: u64,
    claim_nonce: u64,
    spends: Vec<Transaction>,
) -> BlockEnvelopeV3 {
    parents.sort();
    let mut transactions = vec![claim_for(binding, claim_nonce)];
    transactions.extend(spends);
    let mut header = BlockHeaderV3 {
        version: BLOCK_HEADER_VERSION_V3,
        parents,
        timestamp_ns: NS + height * 500_000_000,
        difficulty: BITS,
        nonce: 0,
        // A body the witness encoder rejects (a negative case) gets a
        // placeholder root, so the trial and not the fixture rejects it.
        merkle_root: inspect_dormant_native_hybrid_witness_root_v3(
            &transactions,
            binding,
            budget(),
        )
        .unwrap_or_else(|_| "00".repeat(32)),
        state_root: "33".repeat(32),
        blue_score,
        height,
    };
    header.nonce = (0..4096)
        .find(|nonce| {
            header.nonce = *nonce;
            evaluate_v3_header_pow(&header, CHAIN).unwrap().pow.accepted
        })
        .unwrap();
    BlockEnvelopeV3 {
        chain_id: CHAIN.into(),
        hash: compute_block_hash_v3(&header, CHAIN).unwrap(),
        header,
        transactions,
    }
}

struct Corpus {
    binding: ChainBindingV3,
    tip: BlockId,
    envelopes: BTreeMap<BlockId, BlockEnvelopeV3>,
    opening: Vec<Utxo>,
    /// Fixture names of ordinary spends, by txid.
    names: BTreeMap<String, &'static str>,
    /// Fixture names of the merged siblings, by block hash.
    siblings: BTreeMap<BlockId, &'static str>,
}

impl Corpus {
    fn trial(
        &self,
        hypothesis: DormantGd08OrdinaryHypothesisV3,
    ) -> DormantGd08HybridOrdinaryTrialV3 {
        self.try_trial(hypothesis).unwrap()
    }

    fn try_trial(
        &self,
        hypothesis: DormantGd08OrdinaryHypothesisV3,
    ) -> Result<DormantGd08HybridOrdinaryTrialV3, PulseError> {
        inspect_dormant_native_gd08_hybrid_ordinary_trial(
            &self.binding,
            NS,
            &self.tip,
            &self.envelopes,
            K,
            budget(),
            &self.opening,
            hypothesis,
        )
    }

    fn txid(&self, name: &str) -> String {
        self.names
            .iter()
            .find(|(_, n)| **n == name)
            .map(|(txid, _)| txid.clone())
            .unwrap_or_else(|| panic!("no fixture spend {name}"))
    }

    fn role(&self, report: &DormantGd08HybridOrdinaryTrialV3, sibling: &str) -> DormantGd08Role {
        report
            .ordered
            .iter()
            .find(|block| self.siblings.get(&block.block_hash) == Some(&sibling))
            .unwrap()
            .role
    }
}

/// Opening rows, a selected prefix block P, siblings X/Y/Z of P and the merge
/// M of all three. X and Y spend the same opening row; Z spends independently.
/// M spends the outputs of the GD-08 conflict winner, the loser, Z and P.
fn build(salt: u64, tamper: Tamper) -> Corpus {
    let (genesis, binding) = genesis();
    let (alice, bob, carol, dave) = (signer(0x21), signer(0x42), signer(0x63), signer(0x84));
    let (oa, ob, oc, od) = (
        opening_row(0xa0, &alice, 1_000),
        opening_row(0xb0, &bob, 500),
        opening_row(0xc0, &carol, 300),
        opening_row(0xd0, &dave, 200),
    );
    let none = Tamper::None;
    let p = spend(&binding, &[(&od, &dave)], &alice, 10, 1, none);
    let mut x = spend(&binding, &[(&oa, &alice)], &bob, 10, 2, none);
    if tamper == Tamper::DuplicateInput {
        // The D8 encoder cannot sign or commit this body; the trial must
        // reject the envelope itself.
        x.inputs.push(x.inputs[0].clone());
        x.outputs[0].amount += oa.amount;
    }
    let y = spend(
        &binding,
        &[(&oa, &alice), (&ob, &bob)],
        &carol,
        17,
        3,
        tamper,
    );
    let z = spend(&binding, &[(&oc, &carol)], &dave, 4, 4, none);
    let mut z_body = vec![z.clone()];
    if tamper == Tamper::RepeatedTransaction {
        z_body.push(p.clone());
    }

    let g = genesis.hash.clone();
    let pb = mine(&binding, vec![g.clone()], 1, 1, 1_000, vec![p.clone()]);
    let sibling = |slot: u64, body| {
        mine(
            &binding,
            vec![pb.hash.clone()],
            2,
            2,
            2_000 + salt * 4 + slot,
            body,
        )
    };
    let (sx, sy, sz) = (
        sibling(0, vec![x.clone()]),
        sibling(1, vec![y.clone()]),
        sibling(2, z_body),
    );
    let parents = vec![sx.hash.clone(), sy.hash.clone(), sz.hash.clone()];
    // With K = 1, two siblings are blue: the selected parent (2) plus both
    // merged blues give a committed blue score of 4.
    let merge = |spends| mine(&binding, parents.clone(), 3, 4, 3_000 + salt, spends);
    let mut envelopes = BTreeMap::from([
        (g, genesis),
        (pb.hash.clone(), pb),
        (sx.hash.clone(), sx.clone()),
        (sy.hash.clone(), sy.clone()),
        (sz.hash.clone(), sz.clone()),
    ]);

    // The sibling order does not depend on the merge body: find the winner
    // with an empty merge, then commit M's dependent spends.
    let probe = merge(vec![]);
    let mut probe_envelopes = envelopes.clone();
    probe_envelopes.insert(probe.hash.clone(), probe.clone());
    let headers = probe_envelopes
        .iter()
        .map(|(hash, body)| (hash.clone(), body.header.clone()))
        .collect();
    let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
        CHAIN,
        NS,
        &hex::encode(binding.genesis_hash()),
        &probe.hash,
        &headers,
        K,
    )
    .unwrap();
    let position = |hash: &BlockId| order.ordered.iter().position(|h| h == hash).unwrap();
    let (winner, winner_owner, loser, loser_owner) = if position(&sx.hash) < position(&sy.hash) {
        (&x, &bob, &y, &carol)
    } else {
        (&y, &carol, &x, &bob)
    };
    let m1 = spend(
        &binding,
        &[(&coin(winner, 2), winner_owner)],
        &dave,
        3,
        5,
        none,
    );
    let m2 = spend(
        &binding,
        &[(&coin(loser, 2), loser_owner)],
        &alice,
        5,
        6,
        none,
    );
    let m3 = spend(&binding, &[(&coin(&z, 2), &dave)], &bob, 2, 7, none);
    let m4 = spend(&binding, &[(&coin(&p, 1), &alice)], &carol, 1, 8, none);
    let names = BTreeMap::from([
        (p.txid.clone(), "p"),
        (x.txid.clone(), "x"),
        (y.txid.clone(), "y"),
        (z.txid.clone(), "z"),
        (m1.txid.clone(), "m1-winner-dependent"),
        (m2.txid.clone(), "m2-loser-descendant"),
        (m3.txid.clone(), "m3-red-dependent"),
        (m4.txid.clone(), "m4-prefix-dependent"),
    ]);
    let m = merge(vec![m1, m2, m3, m4]);
    let tip = m.hash.clone();
    envelopes.insert(tip.clone(), m);
    Corpus {
        binding,
        tip,
        envelopes,
        opening: vec![oa, ob, oc, od],
        names,
        siblings: BTreeMap::from([(sx.hash, "X"), (sy.hash, "Y"), (sz.hash, "Z")]),
    }
}

/// The first salt for which the kernel colors Z red and X/Y selected/blue.
/// Roles are derived, never assigned; the search only picks a corpus shape.
fn canonical() -> Corpus {
    (0..64)
        .map(|salt| build(salt, Tamper::None))
        .find(|corpus| {
            let report = corpus.trial(ALL);
            let roles = BTreeSet::from([corpus.role(&report, "X"), corpus.role(&report, "Y")]);
            corpus.role(&report, "Z") == DormantGd08Role::MergeRed
                && roles == BTreeSet::from([DormantGd08Role::Selected, DormantGd08Role::MergeBlue])
        })
        .expect("a salt with the required GD-08 roles")
}

fn names(corpus: &Corpus, txids: &[String]) -> BTreeSet<&'static str> {
    txids.iter().map(|txid| corpus.names[txid]).collect()
}

fn skipped(
    corpus: &Corpus,
    report: &DormantGd08HybridOrdinaryTrialV3,
) -> BTreeSet<(&'static str, DormantGd08OrdinarySkipV3)> {
    report
        .skipped
        .iter()
        .map(|(txid, reason)| (corpus.names[txid], *reason))
        .collect()
}

#[test]
fn hybrid_corpus_accounts_conflicts_red_policy_and_fees() {
    let corpus = canonical();
    let all = corpus.trial(ALL);
    let eligible = corpus.trial(ELIGIBLE);
    assert_eq!(all.order_digest, eligible.order_digest);
    assert_eq!(all.ordered, eligible.ordered);
    let winner_is_x = all.accepted.contains(&corpus.txid("x"));
    let (winner, loser) = if winner_is_x { ("x", "y") } else { ("y", "x") };
    use DormantGd08OrdinarySkipV3::{RedPolicy, UnavailableInput};

    assert_eq!(
        names(&corpus, &all.accepted),
        BTreeSet::from([
            "p",
            winner,
            "z",
            "m1-winner-dependent",
            "m3-red-dependent",
            "m4-prefix-dependent"
        ])
    );
    assert_eq!(
        skipped(&corpus, &all),
        BTreeSet::from([
            (loser, UnavailableInput),
            ("m2-loser-descendant", UnavailableInput)
        ])
    );
    assert_eq!(
        names(&corpus, &eligible.accepted),
        BTreeSet::from(["p", winner, "m1-winner-dependent", "m4-prefix-dependent"])
    );
    assert_eq!(
        skipped(&corpus, &eligible),
        BTreeSet::from([
            (loser, UnavailableInput),
            ("z", RedPolicy),
            ("m2-loser-descendant", UnavailableInput),
            ("m3-red-dependent", UnavailableInput),
        ])
    );

    let winner_fee = if winner_is_x { 10 } else { 17 };
    assert_eq!(all.total_fee, 10 + winner_fee + 4 + 3 + 2 + 1);
    assert_eq!(eligible.total_fee, 10 + winner_fee + 3 + 1);
    for report in [&all, &eligible] {
        assert_eq!(report.opening_balance, 2_000);
        assert_eq!(report.balance + report.total_fee, report.opening_balance);
        assert_eq!(report.fees_by_block.len(), report.ordered.len());
        assert_eq!(
            report.fees_by_block.iter().map(|(_, fee)| fee).sum::<u64>(),
            report.total_fee
        );
    }
    let red = all
        .ordered
        .iter()
        .find(|block| block.role == DormantGd08Role::MergeRed)
        .unwrap();
    let red_fee = |report: &DormantGd08HybridOrdinaryTrialV3| {
        report
            .fees_by_block
            .iter()
            .find(|(hash, _)| hash == &red.block_hash)
            .unwrap()
            .1
    };
    assert_eq!((red_fee(&all), red_fee(&eligible)), (4, 0));
    assert_ne!(all.state_root, eligible.state_root);
}

#[test]
fn reception_order_does_not_change_either_hypothesis() {
    let corpus = canonical();
    let pair = |corpus: &Corpus| {
        let (all, eligible) = (corpus.trial(ALL), corpus.trial(ELIGIBLE));
        (
            all.order_digest.clone(),
            result_json(&all),
            result_json(&eligible),
        )
    };
    let baseline = pair(&corpus);
    let bodies: Vec<_> = corpus.envelopes.values().cloned().collect();
    let mut opening = corpus.opening.clone();
    for rotation in 1..bodies.len() {
        let mut received = bodies.clone();
        received.rotate_left(rotation);
        received.reverse();
        opening.rotate_left(1);
        let permuted = Corpus {
            envelopes: received
                .into_iter()
                .map(|body| (body.hash.clone(), body))
                .collect(),
            opening: opening.clone(),
            binding: corpus.binding.clone(),
            tip: corpus.tip.clone(),
            names: BTreeMap::new(),
            siblings: BTreeMap::new(),
        };
        assert_eq!(pair(&permuted), baseline, "rotation {rotation}");
    }
}

fn assert_rejected(corpus: &Corpus, reason: &str) {
    for hypothesis in [ALL, ELIGIBLE] {
        let error = corpus.try_trial(hypothesis).unwrap_err().to_string();
        assert!(error.contains(reason), "expected {reason:?}, got {error}");
    }
}

/// Another valid witness for the same stable transaction.
fn rewitness(binding: &ChainBindingV3, tx: &Transaction, owner: &Signer) -> Transaction {
    let message = signing_message_v3(tx, binding).unwrap();
    let ed25519 = sign_hybrid(&owner.ed25519, &owner.ml_dsa_65[..], &message)
        .unwrap()
        .ed25519;
    let ml_dsa = ml_dsa_65::sign_with_rnd(
        &owner.ml_dsa_65[..],
        &[7; 32],
        &message,
        crate::hybrid_authorization::HYBRID_AUTH_FIPS_CONTEXT,
    )
    .unwrap();
    let mut variant = tx.clone();
    variant.inputs[0].signature = encode_hybrid_signature_v1(&ed25519, &ml_dsa).unwrap();
    assert_eq!(compute_txid_v3(&variant, binding).unwrap(), tx.txid);
    assert_ne!(variant.inputs[0].signature, tx.inputs[0].signature);
    variant
}

/// Siblings X, Y, Z of genesis and their merge M. X and Z carry one stable
/// transaction with different witnesses; Y conflicts with it or, for a
/// `cross_spend`, spends its output without having it in its past.
fn repeated_corpus(salt: u64, tamper: Tamper, cross_spend: bool) -> Corpus {
    let (genesis, binding) = genesis();
    let (alice, bob, carol) = (signer(0x21), signer(0x42), signer(0x63));
    let (oa, ob) = (
        opening_row(0xa0, &alice, 1_000),
        opening_row(0xb0, &bob, 500),
    );
    let t = spend(&binding, &[(&oa, &alice)], &bob, 10, 1, Tamper::None);
    let variant = match tamper {
        Tamper::None => rewitness(&binding, &t, &alice),
        fault => spend(&binding, &[(&oa, &alice)], &bob, 10, 1, fault),
    };
    assert_eq!(variant.txid, t.txid);
    let y = if cross_spend {
        spend(
            &binding,
            &[(&coin(&t, 1), &bob)],
            &carol,
            3,
            2,
            Tamper::None,
        )
    } else {
        spend(&binding, &[(&ob, &bob)], &carol, 5, 2, Tamper::None)
    };
    let child = spend(
        &binding,
        &[(&coin(&t, 1), &bob)],
        &carol,
        7,
        3,
        Tamper::None,
    );
    let sibling = |slot: u64, tx: &Transaction| {
        mine(
            &binding,
            vec![genesis.hash.clone()],
            1,
            1,
            5_000 + salt * 4 + slot,
            vec![tx.clone()],
        )
    };
    let (sx, sy, sz) = (sibling(0, &t), sibling(1, &y), sibling(2, &variant));
    let m_spends = if cross_spend {
        vec![]
    } else {
        vec![child.clone()]
    };
    let m = mine(
        &binding,
        vec![sx.hash.clone(), sy.hash.clone(), sz.hash.clone()],
        2,
        3,
        6_000 + salt,
        m_spends,
    );
    Corpus {
        tip: m.hash.clone(),
        opening: vec![oa, ob],
        names: BTreeMap::from([(t.txid, "t"), (y.txid, "y"), (child.txid, "t-child")]),
        siblings: BTreeMap::from([
            (sx.hash.clone(), "X"),
            (sy.hash.clone(), "Y"),
            (sz.hash.clone(), "Z"),
        ]),
        envelopes: [genesis, sx, sy, sz, m]
            .into_iter()
            .map(|block| (block.hash.clone(), block))
            .collect(),
        binding,
    }
}

/// Siblings X, Y, Z of genesis; M merges all three, W only X and Y, N merges M
/// and W. Z is red and precedes W, which is blue and cannot see Z. Both carry one
/// stable transaction with different witnesses, at heights 1 and 2.
fn repeated_canonical() -> Corpus {
    let (genesis, binding) = genesis();
    let (alice, bob, carol) = (signer(0x21), signer(0x42), signer(0x63));
    let opening = vec![
        opening_row(0xa0, &alice, 1_000),
        opening_row(0xb0, &bob, 500),
    ];
    let none = Tamper::None;
    let t = spend(&binding, &[(&opening[0], &alice)], &bob, 10, 1, none);
    let variant = rewitness(&binding, &t, &alice);
    let y = spend(&binding, &[(&opening[1], &bob)], &carol, 5, 2, none);
    let child = spend(&binding, &[(&coin(&t, 1), &bob)], &carol, 7, 3, none);
    let g = genesis.hash.clone();
    (0..256)
        .map(|salt| {
            let nonce = |slot: u64| 9_000 + salt * 8 + slot;
            let arm = |slot, spends| mine(&binding, vec![g.clone()], 1, 1, nonce(slot), spends);
            let (sx, sy, sz) = (
                arm(0, vec![]),
                arm(1, vec![y.clone()]),
                arm(2, vec![t.clone()]),
            );
            let (x, y_hash, z) = (sx.hash.clone(), sy.hash.clone(), sz.hash.clone());
            let m = mine(
                &binding,
                vec![x.clone(), y_hash.clone(), z.clone()],
                2,
                3,
                nonce(3),
                vec![],
            );
            let w = mine(
                &binding,
                vec![x, y_hash],
                2,
                3,
                nonce(4),
                vec![variant.clone()],
            );
            let n = mine(
                &binding,
                vec![m.hash.clone(), w.hash.clone()],
                3,
                5,
                nonce(5),
                vec![child.clone()],
            );
            Corpus {
                tip: n.hash.clone(),
                opening: opening.clone(),
                names: BTreeMap::from([
                    (t.txid.clone(), "t"),
                    (y.txid.clone(), "y"),
                    (child.txid.clone(), "t-child"),
                ]),
                siblings: BTreeMap::from([(z, "Z"), (w.hash.clone(), "W")]),
                envelopes: [genesis.clone(), sx, sy, sz, m, w, n]
                    .into_iter()
                    .map(|block| (block.hash.clone(), block))
                    .collect(),
                binding: binding.clone(),
            }
        })
        .find(|corpus| {
            corpus.try_trial(ALL).is_ok_and(|report| {
                let place = |name| {
                    report
                        .ordered
                        .iter()
                        .position(|block| corpus.siblings.get(&block.block_hash) == Some(&name))
                };
                corpus.role(&report, "Z") == DormantGd08Role::MergeRed
                    && corpus.role(&report, "W") == DormantGd08Role::MergeBlue
                    && place("Z") < place("W")
            })
        })
        .expect("a salt with a red occurrence before an eligible one")
}

/// GD-08 rule 2: one stable ID in parallel blocks, with alternative witnesses.
#[test]
fn a_spend_repeated_across_branches_is_accounted_exactly_once() {
    let corpus = repeated_canonical();
    let t = corpus.txid("t");
    for (hypothesis, reason, paid_by) in [
        (ALL, DormantGd08OrdinarySkipV3::UnavailableInput, "Z"),
        // A red occurrence settles nothing, so it cannot suppress the eligible one.
        (ELIGIBLE, DormantGd08OrdinarySkipV3::RedPolicy, "W"),
    ] {
        let report = corpus.trial(hypothesis);
        assert_eq!(
            names(&corpus, &report.accepted),
            BTreeSet::from(["t", "t-child", "y"])
        );
        assert_eq!(report.accepted.len(), 3);
        assert_eq!(report.skipped, [(t.clone(), reason)]);
        assert_eq!((report.total_fee, report.balance), (22, 1_478));
        for (block, fee) in &report.fees_by_block {
            if let Some(name) = corpus.siblings.get(block) {
                assert_eq!(*fee, if *name == paid_by { 10 } else { 0 });
            }
        }
    }
    // Every role assignment settles it once, and no occurrence escapes checking.
    for salt in 0..8 {
        for hypothesis in [ALL, ELIGIBLE] {
            let corpus = repeated_corpus(salt, Tamper::None, false);
            let report = corpus.trial(hypothesis);
            let id = corpus.txid("t");
            assert_eq!(
                report.accepted.iter().filter(|txid| **txid == id).count(),
                1
            );
        }
    }
    for fault in BINDING_TAMPERS {
        for salt in 0..4 {
            assert_rejected(
                &repeated_corpus(salt, fault, false),
                "hybrid signature does not verify",
            );
        }
    }
}

/// Spending a parallel block's output is invalid in every order, not only in the
/// orders that happen to place the spender first.
#[test]
fn provenance_is_judged_in_the_blocks_own_past() {
    let mut spender_first = BTreeSet::new();
    for salt in 0..16 {
        let corpus = repeated_corpus(salt, Tamper::None, true);
        assert_rejected(&corpus, "unknown input provenance");
        let headers = corpus
            .envelopes
            .iter()
            .map(|(hash, body)| (hash.clone(), body.header.clone()))
            .collect();
        let order = derive_dormant_native_gd08_order_from_ghostdag_trial(
            CHAIN,
            NS,
            &hex::encode(corpus.binding.genesis_hash()),
            &corpus.tip,
            &headers,
            K,
        )
        .unwrap();
        let first = order
            .ordered
            .iter()
            .find_map(|hash| corpus.siblings.get(hash))
            .unwrap();
        spender_first.insert(*first == "Y");
    }
    assert_eq!(spender_first, BTreeSet::from([false, true]));
}

#[test]
fn invalid_authorizations_fail_before_any_accounting() {
    // Y would be a conflict loser in some orders: a bad component must still
    // fail the whole corpus rather than be reported as a skipped conflict.
    for tamper in BINDING_TAMPERS {
        assert_rejected(&build(0, tamper), "hybrid signature does not verify");
    }
}

#[test]
fn malformed_corpora_are_rejected_not_reported_as_conflicts() {
    assert_rejected(
        &build(0, Tamper::DuplicateInput),
        "duplicate previous outpoint",
    );
    assert_rejected(
        &build(0, Tamper::RepeatedTransaction),
        "duplicate transaction identity",
    );

    let mut wrong_chain = build(0, Tamper::None);
    wrong_chain.binding =
        ChainBindingV3::new("another-chain", *wrong_chain.binding.genesis_hash()).unwrap();
    assert!(wrong_chain.try_trial(ALL).is_err());
    wrong_chain.binding = ChainBindingV3::new(CHAIN, [0x77; 32]).unwrap();
    assert!(wrong_chain.try_trial(ALL).is_err());

    let mut missing = build(0, Tamper::None);
    let sibling = missing.siblings.keys().next().unwrap().clone();
    missing.envelopes.remove(&sibling);
    assert!(missing.try_trial(ALL).is_err());

    let mut unknown = build(0, Tamper::None);
    unknown.opening.pop();
    assert_rejected(&unknown, "unknown input provenance");

    let mut duplicate_row = build(0, Tamper::None);
    duplicate_row.opening.push(duplicate_row.opening[0].clone());
    assert_rejected(&duplicate_row, "duplicate opening outpoint");

    let mut opening_txid = build(0, Tamper::None);
    let p = opening_txid.txid("p");
    opening_txid.opening.push(Utxo {
        outpoint: OutPoint { txid: p, index: 9 },
        ..opening_txid.opening[0].clone()
    });
    assert_rejected(&opening_txid, "duplicate transaction identity");

    let mut tampered_body = build(0, Tamper::None);
    let tip = tampered_body.tip.clone();
    tampered_body.envelopes.get_mut(&tip).unwrap().transactions[1].fee += 1;
    assert!(tampered_body.try_trial(ALL).is_err());
}

/// G -> P with one spend of a single opening row, for u64 boundary cases.
fn single_spend(amounts: &[u64], fee: u64, rows: &[u64]) -> Corpus {
    let (genesis, binding) = genesis();
    let owner = signer(0x21);
    let opening: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, amount)| opening_row(0xa0 + i as u8, &owner, *amount))
        .collect();
    let mut tx = spend(
        &binding,
        &[(&opening[0], &owner)],
        &owner,
        fee,
        1,
        Tamper::None,
    );
    tx.outputs = amounts
        .iter()
        .map(|amount| TxOutput {
            address: owner.address.clone(),
            amount: *amount,
        })
        .collect();
    let message = signing_message_v3(&tx, &binding).unwrap();
    let signature = sign_hybrid(&owner.ed25519, &owner.ml_dsa_65[..], &message).unwrap();
    tx.inputs[0].signature =
        encode_hybrid_signature_v1(&signature.ed25519, &signature.ml_dsa_65).unwrap();
    tx.txid = compute_txid_v3(&tx, &binding).unwrap();
    let block = mine(&binding, vec![genesis.hash.clone()], 1, 1, 1, vec![tx]);
    Corpus {
        binding,
        tip: block.hash.clone(),
        envelopes: BTreeMap::from([(genesis.hash.clone(), genesis), (block.hash.clone(), block)]),
        opening,
        names: BTreeMap::new(),
        siblings: BTreeMap::new(),
    }
}

#[test]
fn u64_overflow_fails_and_the_exact_boundary_is_accepted() {
    let max = u64::MAX;
    assert_rejected(
        &single_spend(&[max, 1], 0, &[max]),
        "output and fee sum overflow",
    );
    assert_rejected(
        &single_spend(&[max], 1, &[max]),
        "output and fee sum overflow",
    );
    assert_rejected(
        &single_spend(&[1], 0, &[max, 1]),
        "opening balance overflow",
    );
    let edge = single_spend(&[max - 1], 1, &[max]);
    for hypothesis in [ALL, ELIGIBLE] {
        let report = edge.trial(hypothesis);
        assert_eq!((report.balance, report.total_fee), (max - 1, 1));
    }
}

fn row_json(coin: &Utxo) -> Value {
    json!({
        "txid": coin.outpoint.txid,
        "index": coin.outpoint.index,
        "address": coin.address,
        "amount": coin.amount,
        "coinbase": coin.coinbase,
        "height": coin.height,
    })
}

fn role_name(role: DormantGd08Role) -> &'static str {
    match role {
        DormantGd08Role::Selected => "Selected",
        DormantGd08Role::MergeBlue => "MergeBlue",
        DormantGd08Role::MergeRed => "MergeRed",
    }
}

fn result_json(report: &DormantGd08HybridOrdinaryTrialV3) -> Value {
    json!({
        "accepted": report.accepted,
        "skipped": report.skipped.iter().map(|(txid, reason)| json!([
            txid,
            match reason {
                DormantGd08OrdinarySkipV3::RedPolicy => "red-policy",
                DormantGd08OrdinarySkipV3::UnavailableInput => "unavailable-input",
            }
        ])).collect::<Vec<_>>(),
        "fees_by_block": report.fees_by_block.iter().map(|(id, fee)| json!([id, fee])).collect::<Vec<_>>(),
        "total_fee": report.total_fee,
        "balance": report.balance,
        "opening_balance": report.opening_balance,
        "state_root": report.state_root,
        "final_rows": report.final_rows.iter().map(row_json).collect::<Vec<_>>(),
    })
}

/// Five siblings at K=3 force exactly one red. Re-mine the join even
/// when a side branch lies about its root, so the proof still checks.
#[cfg(feature = "pulsehash-study")]
#[test]
fn pulsehash_d8_pre_maturity_requires_zero_genesis_and_all_branch_roots() {
    use crate::pow_v3::pulsehash_cpu_study::CpuProfile;
    use pulsehash::inspect_pulsehash_d8_from_genesis as inspect;

    let (genesis, binding) = genesis();
    let empty = genesis.header.state_root.clone();
    let profile = CpuProfile::new(CHAIN).unwrap();
    let mine_block = |mut parents: Vec<BlockId>, nonce, state_root, spends: Vec<Transaction>| {
        parents.sort();
        let join = parents.len() == 5;
        let height = if join { 2 } else { 1 };
        let mut transactions = vec![claim_for(&binding, nonce)];
        transactions.extend(spends);
        let mut header = BlockHeaderV3 {
            version: BLOCK_HEADER_VERSION_V3,
            parents,
            timestamp_ns: NS + height * 500_000_000,
            difficulty: BITS,
            nonce: 0,
            merkle_root: inspect_dormant_native_hybrid_witness_root_v3(
                &transactions,
                &binding,
                budget(),
            )
            .unwrap(),
            state_root,
            blue_score: if join { 5 } else { 1 },
            height,
        };
        let job = profile.prepare(&header, BITS).unwrap();
        header.nonce = (0..4096).find(|n| job.meets_target(*n)).unwrap();
        BlockEnvelopeV3 {
            chain_id: CHAIN.into(),
            hash: compute_block_hash_v3(&header, CHAIN).unwrap(),
            header,
            transactions,
        }
    };
    let build_join = |wrong_root| {
        let mut blocks = BTreeMap::from([(genesis.hash.clone(), genesis.clone())]);
        let mut parents = Vec::new();
        for nonce in 1..=5 {
            let root = if wrong_root && nonce == 1 {
                "33".repeat(32)
            } else {
                empty.clone()
            };
            let block = mine_block(vec![genesis.hash.clone()], nonce, root, vec![]);
            parents.push(block.hash.clone());
            blocks.insert(block.hash.clone(), block);
        }
        let join = mine_block(parents, 6, empty.clone(), vec![]);
        let tip = join.hash.clone();
        blocks.insert(tip.clone(), join);
        (tip, blocks)
    };
    let (tip, blocks) = build_join(false);
    for (policy, score, atoms) in [(ALL, 6, 2_197_781_383), (ELIGIBLE, 5, 1_831_484_486)] {
        let result = inspect(&binding, NS, &tip, &blocks, policy).unwrap();
        assert_eq!(result.ordinary.opening_balance, 0);
        assert!(result.ordinary.final_rows.is_empty());
        assert_eq!(result.rewards.economic_score, score);
        assert_eq!(result.rewards.issued_atoms, atoms);
        assert_eq!(result.rewards.reserved_atoms, atoms);
        let positions = &result.rewards.positions;
        assert_eq!(positions.len(), 6);
        assert_eq!(positions[0].economic_maturity_ns, Some(3_600_500_000_000));
        let outpoints: BTreeSet<_> = positions
            .iter()
            .filter_map(|p| p.settlement_txid.as_ref())
            .collect();
        assert_eq!(outpoints.len() as u64, score);
    }
    assert!(inspect(&binding, NS + 1, &tip, &blocks, ALL).is_err());
    let (tip, forged) = build_join(true);
    let error = inspect(&binding, NS, &tip, &forged, ELIGIBLE).unwrap_err();
    assert!(error.to_string().contains("pre-maturity branch root"));

    // Even a correctly authorized spend cannot introduce a funded opening row.
    let key = signer(17);
    let coin = opening_row(9, &key, 100);
    let tx = spend(&binding, &[(&coin, &key)], &key, 1, 10, Tamper::None);
    let block = mine_block(vec![genesis.hash.clone()], 7, empty, vec![tx]);
    let tip = block.hash.clone();
    let blocks = BTreeMap::from([(genesis.hash.clone(), genesis), (tip.clone(), block)]);
    let error = inspect(&binding, NS, &tip, &blocks, ALL).unwrap_err();
    assert!(error.to_string().contains("unknown input provenance"));
}

/// Only the immutable fork is multiparent. Re-mine every suffix proof on
/// both clocks, including all rejected candidates at the release boundary.
#[cfg(feature = "pulsehash-study")]
#[test]
fn pulsehash_d8_first_mature_hybrid_spend() {
    use crate::pow_v3::pulsehash_cpu_study::CpuProfile;
    use crate::reward_settlement_v3::settlement_outpoint_v3;
    use crate::tx_v3::compute_wtxid_v3;
    use pulsehash::start_first_maturity_study as start;

    let pins: Value = serde_json::from_str(include_str!(
        "../../../../docs/fixtures/pulsehash_v1_1_maturity_d8.json"
    ))
    .unwrap();
    let chain = pins["chain"].as_str().unwrap();
    let ns = pins["start"].as_u64().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, ns).unwrap();
    assert_eq!(pins["genesis"], genesis.hash);
    let hash = hex::decode(&genesis.hash).unwrap().try_into().unwrap();
    let binding = ChainBindingV3::new(chain, hash).unwrap();
    let empty = genesis.header.state_root.clone();
    let key = signer(17);
    assert_eq!(pins["address"], key.address);
    let profile = CpuProfile::new(chain).unwrap();
    let build = |mut parents: Vec<BlockId>, height, nonce, state_root, tx: Option<Transaction>| {
        parents.sort();
        let mut claim = claim_for(&binding, nonce);
        claim.outputs[0].address = key.address.clone();
        claim.txid = compute_reward_claim_id_v3_bin(&claim, &binding).unwrap();
        let mut transactions = vec![claim];
        transactions.extend(tx);
        let mut header = BlockHeaderV3 {
            version: BLOCK_HEADER_VERSION_V3,
            parents,
            timestamp_ns: ns + height * 500_000_000,
            difficulty: BITS,
            nonce: 0,
            merkle_root: inspect_dormant_native_hybrid_witness_root_v3(
                &transactions,
                &binding,
                budget(),
            )
            .unwrap(),
            state_root,
            blue_score: if height == 1 { 1 } else { height + 3 },
            height,
        };
        let job = profile.prepare(&header, BITS).unwrap();
        header.nonce = (0..4096).find(|n| job.meets_target(*n)).unwrap();
        BlockEnvelopeV3 {
            chain_id: chain.to_owned(),
            hash: compute_block_hash_v3(&header, chain).unwrap(),
            header,
            transactions,
        }
    };
    let mut blocks = BTreeMap::new();
    for nonce in 1..=5 {
        let block = build(vec![genesis.hash.clone()], 1, nonce, empty.clone(), None);
        blocks.insert(block.hash.clone(), block);
    }
    let parents: Vec<_> = blocks.keys().cloned().collect();
    let first = &blocks[&parents[0]];
    let claim = &first.transactions[0].txid;
    let coin = Utxo {
        outpoint: settlement_outpoint_v3(chain, &first.hash, claim),
        address: key.address.clone(),
        amount: 366_296_897,
        height: 1,
        coinbase: true,
    };
    let signed = |tamper| spend(&binding, &[(&coin, &key)], &key, 1, 8801, tamper);
    let tx = signed(Tamper::None);
    assert_eq!(pins["spend"][0], tx.txid);
    assert_eq!(pins["spend"][1], compute_wtxid_v3(&tx, &binding).unwrap());
    blocks.insert(genesis.hash.clone(), genesis);
    let join = build(parents, 2, 6, empty.clone(), None);
    let tip = join.hash.clone();
    assert_eq!(pins["join"], tip);
    blocks.insert(tip.clone(), join);
    assert!(start(&binding, ns + 1, &tip, &blocks, ALL).is_err());
    let unsolved = |mut block: BlockEnvelopeV3| {
        block.header.nonce = 0;
        block.hash.clear();
        block
    };
    for (policy, name, initial) in [(ALL, "all_envelopes", 6), (ELIGIBLE, "eligible_only", 5)] {
        let mut study = start(&binding, ns, &tip, &blocks, policy).unwrap();
        assert_eq!(study.boundary().score, initial);
        let mut transcript = Sha256::new();
        let edges = &pins[name]["edges"];
        for score in initial + 1..=7202 {
            let prior = study.boundary().clone();
            let height = prior.height + 1;
            let make = |r, t| build(vec![prior.tip.clone()], height, height + 4, r, t);
            let edge = &edges[score.saturating_sub(7200) as usize];
            let root = edge["root"].as_str().unwrap().to_owned();
            if score == 7201 {
                assert!(study.coins().is_empty());
                let early = make(root.clone(), Some(tx.clone()));
                assert!(study
                    .build_draft(early.header.timestamp_ns, early.transactions.clone())
                    .is_err());
                let error = study.append(&early).unwrap_err();
                assert!(error.to_string().contains("missing or ineligible UTXO"));
                assert!(study.prepare_job_id(1, &unsolved(early)).is_err());
                let wrong = make(empty.clone(), None);
                let error = study.append(&wrong).unwrap_err();
                assert!(error.to_string().contains("root mismatch"));
                assert_eq!(study.boundary(), &prior);
                assert!(study.coins().is_empty());
            }
            if score == 7202 {
                let mature = &study.coins()[&coin.outpoint];
                assert!(mature.coinbase);
                assert_eq!(mature.amount, coin.amount);
                for fault in BINDING_TAMPERS {
                    let forged = make(root.clone(), Some(signed(fault)));
                    // Isolate the cause: the forged block carries its own valid
                    // PulseHash proof and witness commitment, the same root and
                    // the same signature-free txid as the accepted spend.
                    assert_eq!(forged.transactions[1].txid, tx.txid);
                    assert_eq!(
                        profile
                            .verify_header(&forged.header, BITS)
                            .unwrap()
                            .block_hash,
                        forged.hash
                    );
                    assert_eq!(
                        forged.header.merkle_root,
                        inspect_dormant_native_hybrid_witness_root_v3(
                            &forged.transactions,
                            &binding,
                            budget()
                        )
                        .unwrap()
                    );
                    assert!(study
                        .build_draft(forged.header.timestamp_ns, forged.transactions.clone())
                        .is_err());
                    let error = study.append(&forged).unwrap_err().to_string();
                    assert!(
                        error.contains("hybrid signature does not verify"),
                        "{fault:?}: {error}"
                    );
                    assert!(study.prepare_job_id(2, &unsolved(forged)).is_err());
                    assert_eq!(study.boundary(), &prior);
                    assert!(study.coins().contains_key(&coin.outpoint));
                }
            }
            let block = make(root, (score == 7202).then(|| tx.clone()));
            if score >= 7201 {
                let draft = unsolved(block.clone());
                let generation = score - 7200;
                let before = study.commitments(generation);
                assert!(study.prepare_job_id(0, &draft).is_err());
                let job = study.prepare_job_id(generation, &draft);
                let derived =
                    study.build_draft(draft.header.timestamp_ns, draft.transactions.clone());
                if policy == ELIGIBLE {
                    let derived = derived.unwrap();
                    assert_eq!(derived.header, draft.header);
                    assert_eq!(derived.chain_id, draft.chain_id);
                    assert!(derived.hash.is_empty());
                    assert!(study
                        .build_draft(draft.header.timestamp_ns, vec![])
                        .is_err());
                    assert!(study.build_draft(0, draft.transactions.clone()).is_err());
                    let job = job.unwrap();
                    assert_ne!(job, study.prepare_job_id(generation + 1, &draft).unwrap());
                    let mut different = draft.clone();
                    different.header.timestamp_ns += 1;
                    assert_ne!(job, study.prepare_job_id(generation, &different).unwrap());
                    different.header.nonce = 1;
                    assert!(study.prepare_job_id(generation, &different).is_err());
                } else {
                    assert!(job.is_err());
                    assert!(derived.is_err());
                }
                assert_eq!(study.boundary(), &prior);
                assert_eq!(study.commitments(generation), before);
            }
            study.append(&block).unwrap();
            transcript.update(hex::decode(&block.hash).unwrap());
            if score >= 7200 {
                assert_eq!(&json!(study.boundary()), edge);
            }
        }
        let digest = hex::encode(transcript.finalize());
        assert_eq!(pins[name]["transcript"], digest);
        assert!(!study.coins().contains_key(&coin.outpoint));
        assert_eq!(study.coins().len(), 2);
        let end = study.boundary().clone();
        let error = study.append(&blocks[&tip]).unwrap_err();
        assert!(error.to_string().contains("outside first two maturities"));
        assert_eq!(study.boundary(), &end);
    }
}

/// Test-only accounting over both authenticated views of each D=8 restart.
/// Recompute the graph from the actual recovered bodies. No legacy proof
/// selector or caller-provided classifications enter this path.
#[cfg(feature = "pulsehash-study")]
pub(crate) fn replay_pulsehash_d8(
    binding: &ChainBindingV3,
    genesis_ns: u64,
    tip: &BlockId,
    blocks: &[BlockEnvelopeV3],
    limits: DormantNativeHybridBodyBudgetV3,
    opening: &[Utxo],
) -> Result<Value, PulseError> {
    if !matches!(blocks.len(), 16 | 32) {
        return Err(reject("unexpected D=8 history length"));
    }
    let chain = binding.chain_id();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, genesis_ns)?;
    let mut envelopes = BTreeMap::from([(genesis.hash.clone(), genesis)]);
    for block in blocks {
        let prior = envelopes.insert(block.hash.clone(), block.clone());
        if prior.is_some() {
            return Err(reject("duplicate D=8 block"));
        }
    }
    let order =
        pulsehash::authenticated_order(binding, genesis_ns, tip, &envelopes, limits, opening)?;
    let all = pulsehash::project(binding, &envelopes, opening, ALL, order.clone())?;
    let eligible = pulsehash::project(binding, &envelopes, opening, ELIGIBLE, order)?;
    let ordered: Vec<_> = all
        .ordinary
        .ordered
        .iter()
        .map(|block| json!([block.block_hash, role_name(block.role), block.height]))
        .collect();
    Ok(json!({
        "order_digest": all.ordinary.order_digest,
        "ordered": ordered,
        "all_envelopes": result_json(&all.ordinary),
        "eligible_only": result_json(&eligible.ordinary),
        "rewards": {
            "all_envelopes": all.rewards,
            "eligible_only": eligible.rewards,
        },
    }))
}

/// Rust-derived export. `expected` holds Rust results only; the oracle
/// recomputes both hypotheses from `opening` and `blocks` independently.
fn export(corpus: &Corpus) -> Value {
    export_with(corpus, false)
}

/// `parents` lets the oracle judge repetition and provenance in each block's own
/// past. The original corpus omits it and keeps its published input hash.
fn export_with(corpus: &Corpus, parents: bool) -> Value {
    let all = corpus.trial(ALL);
    let eligible = corpus.trial(ELIGIBLE);
    let blocks: Vec<Value> = all
        .ordered
        .iter()
        .map(|block| {
            let txs: Vec<Value> = ordinary(&corpus.envelopes[&block.block_hash])
                .unwrap()
                .iter()
                .map(|tx| {
                    json!({
                        "txid": tx.txid,
                        "inputs": tx.inputs.iter().map(|input| json!([
                            input.previous_output.txid,
                            input.previous_output.index
                        ])).collect::<Vec<_>>(),
                        "outputs": tx.outputs.iter().map(|output| json!({
                            "address": output.address,
                            "amount": output.amount,
                        })).collect::<Vec<_>>(),
                        "fee": tx.fee,
                    })
                })
                .collect();
            let mut row = json!({
                "id": block.block_hash,
                "role": role_name(block.role),
                "height": block.height,
                "txs": txs,
            });
            if parents {
                row["parents"] = json!(corpus.envelopes[&block.block_hash].header.parents);
            }
            row
        })
        .collect();
    let input = json!({
        "opening": corpus.opening.iter().map(row_json).collect::<Vec<_>>(),
        "blocks": blocks,
    });
    let input_sha256 = hex::encode(Sha256::digest(serde_json::to_vec(&input).unwrap()));
    let source_sha = std::env::var("PULSEDAG_SOURCE_SHA")
        .unwrap_or_else(|_| "unrecorded-local-build".to_owned());
    json!({
        "provenance": {
            "source_sha": source_sha,
            "fixture_version": FIXTURE_VERSION,
            "chain_id": CHAIN,
            "genesis_hash": hex::encode(corpus.binding.genesis_hash()),
            "genesis_timestamp_ns": NS,
            "pow_identity": POW_IDENTITY,
            "authorization": AUTHORIZATION,
            "trial_k": K,
            "order_digest": all.order_digest,
            "hypotheses": ["all_envelopes", "eligible_only"],
            "opening_precondition": OPENING_PRECONDITION,
            "input_sha256": input_sha256,
            "status": "dormant test evidence; not a monetary policy, writer or activation",
        },
        "opening": input["opening"],
        "blocks": input["blocks"],
        "expected": {
            "all_envelopes": result_json(&all),
            "eligible_only": result_json(&eligible),
        },
    })
}

#[test]
fn export_hybrid_gd08_corpus_for_the_independent_oracle() {
    let exported = export(&canonical());
    let roles: BTreeSet<_> = exported["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["role"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        roles,
        BTreeSet::from(["MergeBlue", "MergeRed", "Selected"].map(str::to_owned))
    );
    // Deterministic fixture: identical bytes on every build of the same source.
    assert_eq!(exported, export(&canonical()));
    write_export("PULSEDAG_GD08_HYBRID_EXPORT", &exported);
    write_export(
        "PULSEDAG_GD08_REPEATED_EXPORT",
        &export_with(&repeated_canonical(), true),
    );
}

fn write_export(variable: &str, exported: &Value) {
    if let Ok(path) = std::env::var(variable) {
        let path = std::path::Path::new(&path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut bytes = serde_json::to_vec_pretty(exported).unwrap();
        bytes.push(b'\n');
        std::fs::write(path, bytes).unwrap();
    }
}
