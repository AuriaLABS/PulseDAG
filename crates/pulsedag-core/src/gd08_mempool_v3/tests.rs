use super::*;
use crate::{
    gd08_chain_v3::{
        tests::{live_reward, open, setup, solved},
        Gd08ChainV3,
    },
    spend_authorization_v3::tests::{key, spend_paying, tamper},
    tx_v3_bin::encode_transaction_v3_bin,
    types::Utxo,
};

fn budget() -> AttemptedAuthorizationBudgetV3 {
    AttemptedAuthorizationBudgetV3::new(1_000)
}

fn wire(tx: &Transaction) -> Vec<u8> {
    encode_transaction_v3_bin(tx).unwrap()
}

/// Admit at the current tip. The number of blocks identifies the state.
fn admit(
    pool: &mut Gd08MempoolV3,
    chain: &mut Gd08ChainV3<'_>,
    tx: &Transaction,
    budget: &mut AttemptedAuthorizationBudgetV3,
) -> Result<DormantHybridMempoolAdmissionV3, DormantHybridMempoolRejectV3> {
    let state = chain.index().len() as u64;
    pool.admit(state, chain.ledger().unwrap(), &wire(tx), budget)
}

fn pending(pool: &Gd08MempoolV3, chain: &mut Gd08ChainV3<'_>) -> usize {
    pool.pending(chain.index().len() as u64, chain.ledger().unwrap())
}

fn offered(pool: &mut Gd08MempoolV3, chain: &mut Gd08ChainV3<'_>) -> Vec<String> {
    let offered = pool
        .candidates(chain.index().len() as u64, chain.ledger().unwrap())
        .unwrap();
    // Without a peer that asks, too, the order holds the pool and nothing else.
    assert_eq!(pool.order.len(), pool.len());
    offered.into_iter().map(|tx| tx.txid).collect()
}

fn since(
    pool: &mut Gd08MempoolV3,
    chain: &mut Gd08ChainV3<'_>,
    after: u64,
    limit: usize,
) -> Vec<(u64, String)> {
    let state = chain.index().len() as u64;
    pool.pending_since(state, chain.ledger().unwrap(), after, limit)
        .unwrap()
        .into_iter()
        .map(|(admission, tx)| (admission, tx.txid))
        .collect()
}

#[test]
fn the_pool_follows_the_selected_tip() {
    let (genesis, binding, profile) = setup();
    let alice = key(0x21);
    let mut chain = open(&binding, &profile, &genesis);
    let mut tip = genesis.hash.clone();
    let mut blocks = Vec::new();
    for _ in 0..8 {
        let block = solved(&mut chain, &[&tip], &alice, 500_000_000, vec![]);
        chain.accept(&block).unwrap();
        tip = block.hash.clone();
        blocks.push(block);
    }
    let coins: Vec<Utxo> = blocks
        .iter()
        .filter_map(|block| live_reward(&mut chain, block))
        .collect();
    let pay =
        |at: usize, fee, nonce| spend_paying(&coins[at], &alice, fee, nonce, &binding, &binding);
    let (low, high, middle) = (pay(0, 1, 1), pay(1, 9, 1), pay(2, 5, 1));
    let (mut pool, mut left) = (Gd08MempoolV3::new(&binding).unwrap(), budget());

    assert!(matches!(
        admit(&mut pool, &mut chain, &tamper(&low, true), &mut left),
        Err(DormantHybridMempoolRejectV3::Invalid(_))
    ));
    for tx in [&low, &high, &middle] {
        admit(&mut pool, &mut chain, tx, &mut left).unwrap();
    }
    assert_eq!((pool.len(), pool.admitted()), (3, 3));
    assert_eq!(pending(&pool, &mut chain), 3);
    let ranked = [&high.txid, &middle.txid, &low.txid].map(String::clone);
    assert_eq!(offered(&mut pool, &mut chain), ranked);
    // Peers follow the order of admission instead.
    assert_eq!(
        since(&mut pool, &mut chain, 0, 2),
        [(1, low.txid.clone()), (2, high.txid.clone())]
    );
    assert_eq!(
        since(&mut pool, &mut chain, 2, 2),
        [(3, middle.txid.clone())]
    );
    assert!(since(&mut pool, &mut chain, 3, 2).is_empty());

    // One spend settles and another loses its coin to a spend the pool never saw.
    let block = solved(
        &mut chain,
        &[&tip],
        &alice,
        500_000_000,
        vec![high.clone(), pay(2, 1, 2)],
    );
    chain.accept(&block).unwrap();
    assert_eq!(pending(&pool, &mut chain), 1);
    assert_eq!((pool.len(), pool.admitted()), (3, 3));
    // The first of them stays, with its place in the order.
    assert_eq!(since(&mut pool, &mut chain, 0, 9), [(1, low.txid.clone())]);
    assert_eq!(
        offered(&mut pool, &mut chain),
        std::slice::from_ref(&low.txid)
    );

    assert!(matches!(
        admit(&mut pool, &mut chain, &high, &mut left),
        Err(DormantHybridMempoolRejectV3::Invalid(_))
    ));
}

#[test]
fn a_spend_carried_by_a_red_block_is_offered_again() {
    let (genesis, binding, profile) = setup();
    let (alice, bob) = (key(0x21), key(0x42));
    let mut chain = open(&binding, &profile, &genesis);
    let mut tip = genesis.hash.clone();
    let grow = |chain: &mut Gd08ChainV3<'_>, tip: &mut String| {
        let mut first = None;
        for _ in 0..6 {
            let block = solved(chain, &[tip], &alice, 500_000_000, vec![]);
            chain.accept(&block).unwrap();
            *tip = block.hash.clone();
            first.get_or_insert(block);
        }
        first.unwrap()
    };
    let origin = grow(&mut chain, &mut tip);
    let coin = live_reward(&mut chain, &origin).unwrap();
    let spend = |nonce| spend_paying(&coin, &alice, 1, nonce, &binding, &binding);
    let (mut pool, mut left) = (Gd08MempoolV3::new(&binding).unwrap(), budget());
    admit(&mut pool, &mut chain, &spend(1), &mut left).unwrap();

    let late = solved(&mut chain, &[&tip], &bob, 500_000_000, vec![spend(1)]);
    chain.accept(&late).unwrap();
    assert_eq!(pending(&pool, &mut chain), 0);
    grow(&mut chain, &mut tip);
    let join = solved(&mut chain, &[&tip, &late.hash], &alice, 500_000_000, vec![]);
    chain.accept(&join).unwrap();
    assert!(chain.ledger().unwrap().live().contains_key(&coin.outpoint));

    assert_eq!(pending(&pool, &mut chain), 1);
    assert_eq!(offered(&mut pool, &mut chain), [spend(1).txid]);
}
