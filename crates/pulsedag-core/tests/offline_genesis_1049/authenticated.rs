//! In-memory rehearsal only. All keys are deterministic test material.

use super::{check_vector, genesis, rules_digest, NS, RULES};
use ed25519_dalek::SigningKey;
use pulsedag_core::block_envelope_v3::BlockEnvelopeV3;
use pulsedag_core::gd08_chain_v3::Gd08ChainV3;
use pulsedag_core::header_v3::compute_block_hash_v3;
use pulsedag_core::hybrid_authorization::sign_hybrid;
use pulsedag_core::monetary_v3::PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3 as INTERVAL;
use pulsedag_core::pow_v3::pulsehash_cpu_study::CpuProfile;
use pulsedag_core::reward_settlement_v3::build_dormant_hybrid_reward_claim_v3 as reward;
use pulsedag_core::tx_v3::{compute_txid_v3, signing_message_v3, TRANSACTION_VERSION_V3};
use pulsedag_core::{
    address_from_hybrid_public_key_v1, encode_hybrid_public_key_v1, encode_hybrid_signature_v1,
    ml_dsa_65, ChainBindingV3, OutPoint, Transaction, TxInput, TxOutput, Utxo,
};

const FEE: u64 = 1_000;
const OWNER: [u8; 32] = [41; 32];

fn draft(
    chain: &mut Gd08ChainV3<'_>,
    binding: &ChainBindingV3,
    address: &str,
    spend: Option<Transaction>,
) -> Result<BlockEnvelopeV3, pulsedag_core::PulseError> {
    let parent = chain.index().selected_tip().to_owned();
    let height = chain.index().header(&parent).unwrap().height + 1;
    let time = NS + height * INTERVAL;
    let mut body = vec![reward(address, height, binding).unwrap()];
    body.extend(spend);
    chain.draft(vec![parent], time, body)
}

fn accept(chain: &mut Gd08ChainV3<'_>, profile: &CpuProfile, mut block: BlockEnvelopeV3) {
    let job = profile
        .prepare(&block.header, block.header.difficulty)
        .unwrap();
    block.header.nonce = (0..4_096).find(|n| job.meets_target(*n)).unwrap();
    block.hash = compute_block_hash_v3(&block.header, &block.chain_id).unwrap();
    let receipt = chain.accept(&block).unwrap();
    assert!(receipt.selected);
    assert_eq!(receipt.totals.score, block.header.height);
}

fn payment(
    coin: &Utxo,
    public_key: &str,
    secret: &[u8],
    local: &ChainBindingV3,
    signed_for: &ChainBindingV3,
) -> Transaction {
    let mut tx = Transaction {
        txid: String::new(),
        version: TRANSACTION_VERSION_V3,
        inputs: vec![TxInput {
            previous_output: coin.outpoint.clone(),
            public_key: public_key.to_owned(),
            signature: String::new(),
        }],
        outputs: vec![TxOutput {
            address: coin.address.clone(),
            amount: coin.amount - FEE,
        }],
        fee: FEE,
        nonce: 1,
    };
    let message = signing_message_v3(&tx, signed_for).unwrap();
    let sig = sign_hybrid(&OWNER, secret, &message).unwrap();
    tx.inputs[0].signature = encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65).unwrap();
    tx.txid = compute_txid_v3(&tx, local).unwrap();
    tx
}

#[test]
fn gd08_settles_only_the_d9_spend_bound_to_the_signed_rehearsal() {
    let pin = check_vector(RULES, Some(rules_digest()));
    let authority = [73; 32];
    let ed = SigningKey::from_bytes(&authority)
        .verifying_key()
        .to_bytes();
    let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
    let signature = sign_hybrid(&authority, &secret, pin.payload()).unwrap();
    let mut changed = pin.payload().to_vec();
    // Even a valid signature over a different configuration cannot replace the local pin.
    let config_start = changed.len() - 3 * 32 - 8;
    changed[config_start] ^= 1;
    let other = sign_hybrid(&authority, &secret, &changed).unwrap();
    assert!(pin.authenticate(&changed, &ed, &pq, &other).is_none());
    let mut broken = signature.clone();
    broken.ed25519[0] ^= 1;
    assert!(pin.authenticate(pin.payload(), &ed, &pq, &broken).is_none());
    let mut broken = signature.clone();
    broken.ml_dsa_65[0] ^= 1;
    assert!(pin.authenticate(pin.payload(), &ed, &pq, &broken).is_none());
    let authenticated = pin
        .authenticate(pin.payload(), &ed, &pq, &signature)
        .unwrap();
    let binding = authenticated.binding();
    let initial = genesis(binding.chain_id(), NS).unwrap();
    let profile = CpuProfile::new(binding.chain_id()).unwrap();
    let mut chain = Gd08ChainV3::new(binding, &profile, &initial).unwrap();
    assert_eq!(chain.tip_state().unwrap().1.issued, 0);

    let owner = SigningKey::from_bytes(&OWNER).verifying_key().to_bytes();
    let (ml, signer) = ml_dsa_65::keygen_from_seed(&[42; 32]);
    let key = encode_hybrid_public_key_v1(&owner, &ml).unwrap();
    let address = address_from_hybrid_public_key_v1(&key).unwrap();
    for _ in 0..7_200 {
        let block = draft(&mut chain, binding, &address, None).unwrap();
        accept(&mut chain, &profile, block);
    }
    assert!(chain.ledger().unwrap().live().is_empty());
    let block = draft(&mut chain, binding, &address, None).unwrap();
    accept(&mut chain, &profile, block);
    let live = chain.ledger().unwrap().live();
    assert_eq!(live.len(), 1);
    let coin = live.values().next().unwrap().clone();
    assert!(coin.coinbase && coin.height == 1);

    // Keep the input, body and local txid identical across all signing domains.
    let pay = |domain: &ChainBindingV3| payment(&coin, &key, &signer, binding, domain);
    let valid = pay(binding);
    let foreign = ChainBindingV3::new("ab".repeat(32), *binding.genesis_hash()).unwrap();
    let stale = ChainBindingV3::new(binding.chain_id(), [0xcd; 32]).unwrap();
    let mut invalid = vec![pay(&foreign), pay(&stale)];
    for change_ed in [true, false] {
        let mut tx = valid.clone();
        let input = &mut tx.inputs[0];
        let mut sig = pulsedag_core::decode_hybrid_signature_v1(&input.signature).unwrap();
        if change_ed {
            sig.ed25519[0] ^= 1;
        } else {
            sig.ml_dsa_65[0] ^= 1;
        }
        input.signature = encode_hybrid_signature_v1(&sig.ed25519, &sig.ml_dsa_65).unwrap();
        invalid.push(tx);
    }
    let before = chain.ledger().unwrap().state_root();
    for tx in invalid {
        assert_eq!(tx.txid, valid.txid);
        assert!(draft(&mut chain, binding, &address, Some(tx)).is_err());
        assert_eq!(chain.ledger().unwrap().state_root(), before);
        assert_eq!(chain.tip_state().unwrap().1.score, 7_201);
    }

    let block = draft(&mut chain, binding, &address, Some(valid.clone())).unwrap();
    accept(&mut chain, &profile, block);
    let output = OutPoint {
        txid: valid.txid.clone(),
        index: 0,
    };
    let ledger = chain.ledger().unwrap();
    assert_eq!(ledger.totals().score, 7_202);
    assert_eq!(ledger.totals().fees, FEE);
    assert!(!ledger.live().contains_key(&coin.outpoint));
    assert_eq!(ledger.live()[&output].amount, coin.amount - FEE);
    let settled = ledger.state_root();
    assert!(draft(&mut chain, binding, &address, Some(valid)).is_err());
    assert_eq!(chain.ledger().unwrap().state_root(), settled);
    assert_eq!(chain.tip_state().unwrap().1.fees, FEE);
    chain.ledger().unwrap().audit().unwrap();
}
