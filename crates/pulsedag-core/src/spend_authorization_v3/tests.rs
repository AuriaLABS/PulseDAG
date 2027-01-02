use super::*;
use crate::{
    block_envelope_v3::inspect_dormant_native_hybrid_witness_root_v3,
    header_v3::{compute_block_hash_v3, BlockHeaderV3},
    hybrid_authorization::{sign_hybrid, HYBRID_AUTH_FIPS_CONTEXT},
    ml_dsa_65,
    pqc::{
        address_from_hybrid_public_key_v1, decode_hybrid_signature_v1, encode_hybrid_public_key_v1,
        encode_hybrid_signature_v1,
    },
    protocol::BLOCK_HEADER_VERSION_V3,
    reward_settlement_v3::build_dormant_hybrid_reward_claim_v3,
    tx::{address_from_public_key, compute_txid_v2, signing_message_v2, TRANSACTION_VERSION_V2},
    tx_v3::{compute_txid_v3, compute_wtxid_v3, signing_message_v3, TRANSACTION_VERSION_V3},
    types::{TxInput, TxOutput},
};
use ed25519_dalek::{Signer as _, SigningKey};

const CHAIN: &str = "pulsedag-testnet-v3";
const BUDGET: DormantNativeHybridBodyBudgetV3 =
    DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;

type View = BTreeMap<OutPoint, Utxo>;

pub(crate) struct Key {
    ed: [u8; 32],
    ml: Vec<u8>,
    public_key: String,
    pub(crate) address: String,
}

pub(crate) fn key(seed: u8) -> Key {
    let ed = [seed; 32];
    let ed_public = SigningKey::from_bytes(&ed).verifying_key().to_bytes();
    let (ml_public, ml) = ml_dsa_65::keygen_from_seed(&[seed ^ 0x5a; 32]);
    let public_key = encode_hybrid_public_key_v1(&ed_public, &ml_public).unwrap();
    let address = address_from_hybrid_public_key_v1(&public_key).unwrap();
    Key {
        ed,
        ml: ml.to_vec(),
        public_key,
        address,
    }
}

fn binding() -> ChainBindingV3 {
    ChainBindingV3::new(CHAIN, [0xab; 32]).unwrap()
}

fn coin(tag: u8, owner: &Key, amount: u64) -> Utxo {
    Utxo {
        outpoint: OutPoint {
            txid: format!("{tag:02x}").repeat(32),
            index: 0,
        },
        address: owner.address.clone(),
        amount,
        coinbase: false,
        height: 1,
    }
}

fn view(coins: &[&Utxo]) -> View {
    coins
        .iter()
        .map(|coin| (coin.outpoint.clone(), (*coin).clone()))
        .collect()
}

fn output_of(tx: &Transaction, height: u64) -> Utxo {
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

/// Spend `from` entirely to `owner` with fee 1, signed for `signed_for`.
pub(crate) fn spend_for(
    from: &Utxo,
    owner: &Key,
    nonce: u64,
    local: &ChainBindingV3,
    signed_for: &ChainBindingV3,
) -> Transaction {
    spend_paying(from, owner, 1, nonce, local, signed_for)
}

pub(crate) fn spend_paying(
    from: &Utxo,
    owner: &Key,
    fee: u64,
    nonce: u64,
    local: &ChainBindingV3,
    signed_for: &ChainBindingV3,
) -> Transaction {
    let mut tx = Transaction {
        txid: String::new(),
        version: TRANSACTION_VERSION_V3,
        inputs: vec![TxInput {
            previous_output: from.outpoint.clone(),
            public_key: owner.public_key.clone(),
            signature: String::new(),
        }],
        outputs: vec![TxOutput {
            address: owner.address.clone(),
            amount: from.amount - fee,
        }],
        fee,
        nonce,
    };
    let message = signing_message_v3(&tx, signed_for).unwrap();
    let signature = sign_hybrid(&owner.ed, &owner.ml, &message).unwrap();
    tx.inputs[0].signature =
        encode_hybrid_signature_v1(&signature.ed25519, &signature.ml_dsa_65).unwrap();
    tx.txid = compute_txid_v3(&tx, local).unwrap();
    tx
}

fn spend(from: &Utxo, owner: &Key, nonce: u64) -> Transaction {
    spend_for(from, owner, nonce, &binding(), &binding())
}

/// Break one signature component; both keep their exact canonical size.
pub(crate) fn tamper(tx: &Transaction, ed25519: bool) -> Transaction {
    let mut tx = tx.clone();
    let mut signature = decode_hybrid_signature_v1(&tx.inputs[0].signature).unwrap();
    if ed25519 {
        signature.ed25519[0] ^= 1;
    } else {
        signature.ml_dsa_65[0] ^= 1;
    }
    tx.inputs[0].signature =
        encode_hybrid_signature_v1(&signature.ed25519, &signature.ml_dsa_65).unwrap();
    tx
}

fn body(height: u64, owner: &Key, spends: Vec<Transaction>) -> BlockEnvelopeV3 {
    let mut transactions =
        vec![build_dormant_hybrid_reward_claim_v3(&owner.address, height, &binding()).unwrap()];
    transactions.extend(spends);
    seal(height, transactions)
}

fn seal(height: u64, transactions: Vec<Transaction>) -> BlockEnvelopeV3 {
    let header = BlockHeaderV3 {
        version: BLOCK_HEADER_VERSION_V3,
        parents: vec!["ab".repeat(32)],
        timestamp_ns: 1_800_000_000_000_000_000 + height,
        difficulty: 0x207f_ffff,
        nonce: 0,
        merkle_root: inspect_dormant_native_hybrid_witness_root_v3(
            &transactions,
            &binding(),
            BUDGET,
        )
        .unwrap(),
        state_root: "33".repeat(32),
        blue_score: height,
        height,
    };
    BlockEnvelopeV3 {
        chain_id: CHAIN.into(),
        hash: compute_block_hash_v3(&header, CHAIN).unwrap(),
        header,
        transactions,
    }
}

fn same_view(a: &View, b: &View) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(id, coin)| b.get(id).is_some_and(|other| same_record(coin, other)))
}

/// A linear position: every other block is in its past.
fn at(block: &str, height: u64) -> SpendPositionV3<'_> {
    SpendPositionV3 {
        block,
        height,
        in_past: &|_| true,
    }
}

fn rejected<T: std::fmt::Debug>(result: Result<T, PulseError>, reason: &str) {
    let error = result.unwrap_err().to_string();
    assert!(error.contains(reason), "expected {reason:?}, got {error}");
}

#[test]
fn both_components_over_the_local_message_are_required() {
    let (alice, local) = (key(0x21), binding());
    let funding = coin(1, &alice, 100);
    let live = view(&[&funding]);
    let good = spend(&funding, &alice, 1);
    // Shared by all: knowing the good spend must not help any other.
    let checked = CheckedSignaturesV3::default();
    let proof = authorize_spend_v3(&good, &local, &live, &checked).unwrap();
    assert_eq!(proof.transaction().txid, good.txid);
    assert_eq!(proof.binding(), &local);
    assert!(same_record(&proof.inputs()[0], &funding));

    for ed25519 in [true, false] {
        let bad = tamper(&good, ed25519);
        assert_eq!(compute_txid_v3(&bad, &local).unwrap(), good.txid);
        rejected(
            authorize_spend_v3(&bad, &local, &live, &checked),
            "hybrid signature does not verify",
        );
    }
    let foreign_chain = ChainBindingV3::new("another-chain", *local.genesis_hash()).unwrap();
    let foreign_genesis = ChainBindingV3::new(CHAIN, [0x77; 32]).unwrap();
    for foreign in [&foreign_chain, &foreign_genesis] {
        let replayed = spend_for(&funding, &alice, 1, &local, foreign);
        rejected(
            authorize_spend_v3(&replayed, &local, &live, &checked),
            "hybrid signature does not verify",
        );
        // The untouched foreign transaction fails on its identity already.
        let native = spend_for(&funding, &alice, 1, foreign, foreign);
        rejected(
            authorize_spend_v3(&native, &local, &live, &checked),
            "stable txid mismatch",
        );
    }
    let thief = spend(&funding, &key(0x42), 1);
    assert!(authorize_spend_v3(&thief, &local, &live, &checked).is_err());
}

/// A verified spend skips nothing but its signatures.
#[test]
fn a_known_spend_still_needs_its_state() {
    let (alice, local) = (key(0x21), binding());
    let funding = coin(1, &alice, 100);
    let live = view(&[&funding]);
    let good = spend(&funding, &alice, 1);
    let checked = CheckedSignaturesV3::default();
    let _ = authorize_spend_v3(&good, &local, &live, &checked).unwrap();
    let digest = |tx| CheckedSignaturesV3::key(&signing_message_v3(tx, &local).unwrap(), tx);
    assert!(checked.contains(&digest(&good)));
    let refused = |tx: &Transaction, live: &View| {
        assert!(authorize_spend_v3(tx, &local, live, &checked).is_err());
    };

    refused(&good, &View::new());
    let (mut poorer, mut stolen) = (funding.clone(), funding.clone());
    poorer.amount -= 1;
    stolen.address = key(0x42).address;
    refused(&good, &view(&[&poorer]));
    refused(&good, &view(&[&stolen]));
    let mut renamed = good.clone();
    renamed.txid = "00".repeat(32);
    refused(&renamed, &live);

    // The witness of a known spend does not carry over to another message. Each of these
    // has its right identity, so only the signatures are wrong.
    let mut other = good.clone();
    other.nonce += 1;
    other.txid = compute_txid_v3(&other, &local).unwrap();
    refused(&other, &live);
    for foreign in [
        ChainBindingV3::new("pulsedag-testnet-v4", [0xab; 32]).unwrap(),
        ChainBindingV3::new(CHAIN, [0xac; 32]).unwrap(),
    ] {
        let mut moved = good.clone();
        moved.txid = compute_txid_v3(&moved, &foreign).unwrap();
        assert!(authorize_spend_v3(&moved, &foreign, &live, &checked).is_err());
    }

    // A failure is not remembered, and the memory is really used.
    let bad = tamper(&good, true);
    refused(&bad, &live);
    assert!(!checked.contains(&digest(&bad)));
    checked.remember(digest(&bad));
    let _ = authorize_spend_v3(&bad, &local, &live, &checked).unwrap();
}

/// A spend the classical v2 validator accepts has no route to a v3 proof, whether it
/// keeps its version, is relabelled, or spends a classical address.
#[test]
fn a_valid_classical_spend_never_obtains_a_proof() {
    let local = binding();
    let signing = SigningKey::from_bytes(&[9; 32]);
    let public_key = hex::encode(signing.verifying_key().to_bytes());
    let mut funding = coin(1, &key(0x21), 100);
    funding.address = address_from_public_key(&public_key);
    let mut tx = Transaction {
        txid: String::new(),
        version: TRANSACTION_VERSION_V2,
        inputs: vec![TxInput {
            previous_output: funding.outpoint.clone(),
            public_key,
            signature: String::new(),
        }],
        outputs: vec![TxOutput {
            address: key(0x21).address,
            amount: 99,
        }],
        fee: 1,
        nonce: 1,
    };
    let message = signing_message_v2(&tx, CHAIN).unwrap();
    tx.inputs[0].signature = hex::encode(signing.sign(&message).to_bytes());
    tx.txid = compute_txid_v2(&tx, CHAIN).unwrap();

    let mut classical = crate::genesis::init_chain_state(CHAIN.into());
    classical
        .utxo
        .utxos
        .insert(funding.outpoint.clone(), funding.clone());
    crate::validation_v2::validate_transaction_v2(&tx, &classical, CHAIN).unwrap();

    let live = view(&[&funding]);
    assert!(authorize_spend_v3(&tx, &local, &live, &Default::default()).is_err());
    let mut relabelled = tx.clone();
    relabelled.version = TRANSACTION_VERSION_V3;
    assert!(authorize_spend_v3(&relabelled, &local, &live, &Default::default()).is_err());
}

#[test]
fn apply_is_atomic_and_bound_to_the_authorized_records() {
    let (alice, local) = (key(0x21), binding());
    let funding = coin(1, &alice, 100);
    let opening = view(&[&funding]);
    let tx = spend(&funding, &alice, 1);
    let proof = authorize_spend_v3(&tx, &local, &opening, &Default::default()).unwrap();

    // The same outpoint with any changed field is not the authorized record.
    for change in 0..3 {
        let mut other = funding.clone();
        match change {
            0 => other.amount += 1,
            1 => other.address = key(0x42).address,
            _ => other.coinbase = true,
        }
        let mut live = view(&[&other]);
        rejected(proof.apply(&mut live, 5), "differs from the authorized");
        assert!(same_view(&live, &view(&[&other])));
    }
    let created = output_of(&tx, 5);
    let mut collision = view(&[&funding, &created]);
    rejected(proof.apply(&mut collision, 5), "output identity reused");
    assert!(same_view(&collision, &view(&[&funding, &created])));

    let mut live = opening;
    assert_eq!(
        proof.apply(&mut live, 5).unwrap(),
        SpendApplicationV3::Applied { fee: 1 }
    );
    assert!(same_view(&live, &view(&[&created])));
    assert_eq!(
        proof.apply(&mut live, 5).unwrap(),
        SpendApplicationV3::UnavailableInput
    );
    assert!(same_view(&live, &view(&[&created])));
}

#[test]
fn conflict_losers_and_their_descendants_are_authorized_but_never_spendable() {
    let (alice, local) = (key(0x21), binding());
    let funding = coin(1, &alice, 100);
    let opening = view(&[&funding]);
    let winner = spend(&funding, &alice, 1);
    let loser = spend(&funding, &alice, 2);
    let child = spend(&output_of(&loser, 3), &alice, 3);
    let bad_loser = tamper(&spend(&funding, &alice, 4), false);
    let bad_child = tamper(&spend(&output_of(&loser, 3), &alice, 5), true);
    let phantom = spend(&coin(7, &alice, 50), &alice, 6);

    let mut provenance = SpendProvenanceV3::new(&local, opening.clone()).unwrap();
    let mut proofs = vec![provenance.authorize_spend(&winner, at("a", 2)).unwrap()];
    // Losing the order does not excuse an invalid signature or a phantom input.
    for (tx, reason) in [
        (&bad_loser, "hybrid signature does not verify"),
        (&child, "unknown input provenance"),
        (&phantom, "unknown input provenance"),
        (&winner, "duplicate transaction identity"),
    ] {
        rejected(provenance.authorize_spend(tx, at("b", 3)), reason);
    }
    proofs.push(provenance.authorize_spend(&loser, at("b", 3)).unwrap());
    rejected(
        provenance.authorize_spend(&bad_child, at("c", 4)),
        "hybrid signature does not verify",
    );
    proofs.push(provenance.authorize_spend(&child, at("c", 4)).unwrap());

    let mut live = opening;
    let outcomes: Vec<_> = proofs
        .iter()
        .zip(2..)
        .map(|(proof, height)| proof.apply(&mut live, height).unwrap())
        .collect();
    assert_eq!(
        outcomes,
        [
            SpendApplicationV3::Applied { fee: 1 },
            SpendApplicationV3::UnavailableInput,
            SpendApplicationV3::UnavailableInput,
        ]
    );
    assert!(same_view(&live, &view(&[&output_of(&winner, 2)])));
}

#[test]
fn a_body_is_authorized_completely_or_leaves_no_provenance() {
    let (alice, local) = (key(0x21), binding());
    let funding = coin(1, &alice, 100);
    let parent = spend(&funding, &alice, 1);
    let child = spend(&output_of(&parent, 2), &alice, 2);
    let good = body(2, &alice, vec![parent.clone(), child.clone()]);
    let broken = body(2, &alice, vec![parent.clone(), tamper(&child, false)]);
    let reversed = body(2, &alice, vec![child, parent.clone()]);

    let mut provenance = SpendProvenanceV3::new(&local, view(&[&funding])).unwrap();
    rejected(
        provenance.authorize_body(&broken, &|_| true, BUDGET),
        "hybrid signature does not verify",
    );
    rejected(
        provenance.authorize_body(&reversed, &|_| true, BUDGET),
        "unknown input provenance",
    );
    assert!(same_view(&provenance.records, &view(&[&funding])));
    assert!(provenance.occurrences.is_empty());

    let proof = provenance.authorize_body(&good, &|_| true, BUDGET).unwrap();
    assert_eq!(proof.envelope().hash, good.hash);
    assert_eq!(proof.claim().unwrap().txid, good.transactions[0].txid);
    assert_eq!(proof.spends().len(), 2);
    rejected(
        provenance.authorize_body(&good, &|_| true, BUDGET),
        "duplicate transaction identity",
    );
}

/// The stable txid excludes signatures, so only the witness root binds them. Another
/// *valid* witness for the same txid must not fit under a sealed header.
#[test]
fn a_sealed_body_binds_its_exact_witness_and_its_claim() {
    let (alice, local) = (key(0x21), binding());
    let funding = coin(1, &alice, 100);
    let tx = spend(&funding, &alice, 1);
    let mut sealed = body(2, &alice, vec![tx.clone()]);

    let message = signing_message_v3(&tx, &local).unwrap();
    let ed = decode_hybrid_signature_v1(&tx.inputs[0].signature)
        .unwrap()
        .ed25519;
    let ml =
        ml_dsa_65::sign_with_rnd(&alice.ml, &[7; 32], &message, HYBRID_AUTH_FIPS_CONTEXT).unwrap();
    let mut variant = tx.clone();
    variant.inputs[0].signature = encode_hybrid_signature_v1(&ed, &ml).unwrap();
    assert_eq!(compute_txid_v3(&variant, &local).unwrap(), tx.txid);
    assert_ne!(
        compute_wtxid_v3(&variant, &local).unwrap(),
        compute_wtxid_v3(&tx, &local).unwrap()
    );
    let opening = view(&[&funding]);
    let _ = authorize_spend_v3(&variant, &local, &opening, &Default::default()).unwrap();
    sealed.transactions[1] = variant;
    let mut provenance = SpendProvenanceV3::new(&local, opening).unwrap();
    rejected(
        provenance.authorize_body(&sealed, &|_| true, BUDGET),
        "witness root mismatch",
    );

    let unclaimed = seal(2, vec![tx.clone()]);
    assert!(provenance
        .authorize_body(&unclaimed, &|_| true, BUDGET)
        .is_err());
    let tight = DormantNativeHybridBodyBudgetV3 {
        max_hybrid_authorizations: 0,
        ..BUDGET
    };
    let sealed = body(2, &alice, vec![tx]);
    rejected(
        provenance.authorize_body(&sealed, &|_| true, tight),
        "authorization budget exceeded",
    );
    let _ = provenance
        .authorize_body(&sealed, &|_| true, BUDGET)
        .unwrap();
}

#[test]
fn malformed_opening_records_are_rejected() {
    let (alice, local) = (key(0x21), binding());
    let funding = coin(1, &alice, 100);
    let misfiled = BTreeMap::from([(coin(2, &alice, 1).outpoint, funding.clone())]);
    rejected(
        SpendProvenanceV3::new(&local, misfiled),
        "malformed opening record",
    );
    rejected(
        SpendProvenanceV3::new(&local, view(&[&coin(1, &alice, 0)])),
        "malformed opening record",
    );
}

/// Occurrences at different heights: the child was authorized against one of them and
/// must still apply when accounting accepted the other.
#[test]
fn a_repeated_spend_keeps_its_descendants_valid_at_either_height() {
    let (alice, local) = (key(0x21), binding());
    let funding = coin(1, &alice, 100);
    let opening = view(&[&funding]);
    let parent = spend(&funding, &alice, 1);
    let child = spend(&output_of(&parent, 2), &alice, 2);
    let none = |_: &str| false;
    let side = |block, height| SpendPositionV3 {
        block,
        height,
        in_past: &none,
    };
    let mut provenance = SpendProvenanceV3::new(&local, opening.clone()).unwrap();
    let first = provenance.authorize_spend(&parent, side("a", 2)).unwrap();
    rejected(
        provenance.authorize_spend(&parent, side("a", 2)),
        "duplicate transaction identity",
    );
    // A parallel block cannot see the first occurrence, so it cannot spend it.
    rejected(
        provenance.authorize_spend(&child, side("b", 5)),
        "unknown input provenance",
    );
    let second = provenance.authorize_spend(&parent, side("b", 5)).unwrap();
    let sees_b = |hash: &str| hash == "b";
    let spender = provenance
        .authorize_spend(
            &child,
            SpendPositionV3 {
                block: "c",
                height: 6,
                in_past: &sees_b,
            },
        )
        .unwrap();
    for (winner, loser, height) in [(&first, &second, 2), (&second, &first, 5)] {
        let mut live = opening.clone();
        assert_eq!(
            winner.apply(&mut live, height).unwrap(),
            SpendApplicationV3::Applied { fee: 1 }
        );
        assert!(same_view(&live, &view(&[&output_of(&parent, height)])));
        assert_eq!(
            loser.apply(&mut live, 9).unwrap(),
            SpendApplicationV3::UnavailableInput
        );
        assert_eq!(
            spender.apply(&mut live, 6).unwrap(),
            SpendApplicationV3::Applied { fee: 1 }
        );
    }
}

/// Rolling back one failed body must not erase another block's occurrence.
#[test]
fn a_failed_body_keeps_occurrences_of_parallel_blocks() {
    let (alice, local) = (key(0x21), binding());
    let funding = coin(1, &alice, 100);
    let parent = spend(&funding, &alice, 1);
    let child = spend(&output_of(&parent, 2), &alice, 2);
    let good = body(2, &alice, vec![parent.clone()]);
    let broken = body(3, &alice, vec![parent.clone(), tamper(&child, true)]);
    let last = body(4, &alice, vec![child.clone()]);
    let mut provenance = SpendProvenanceV3::new(&local, view(&[&funding])).unwrap();
    let _ = provenance
        .authorize_body(&good, &|_| false, BUDGET)
        .unwrap();
    rejected(
        provenance.authorize_body(&broken, &|_| false, BUDGET),
        "hybrid signature does not verify",
    );
    let sees_good = |hash: &str| hash == good.hash;
    let _ = provenance
        .authorize_body(&last, &sees_good, BUDGET)
        .unwrap();
}
