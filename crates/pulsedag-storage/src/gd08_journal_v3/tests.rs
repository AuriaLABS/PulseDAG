use super::*;
use pulsedag_core::{
    genesis_v3::dormant_native_genesis_envelope_v3_ns, header_v3::compute_block_hash_v3,
    hybrid_authorization::sign_hybrid, ml_dsa_65, pqc::pq_address_from_commitment_v1,
    pulsehash_startup_study::D8StartupPin,
    reward_settlement_v3::build_dormant_hybrid_reward_claim_v3, ChainBindingV3,
};
use serde_json::Value;
use std::{fs, path::PathBuf};

pub(super) const NS: u64 = 1_800_000_000_000_000_001;

pub(super) struct Fixture {
    pub path: PathBuf,
    pub genesis: BlockEnvelopeV3,
    pub pin: D8StartupPin,
    pub profile: CpuProfile,
}

pub(super) fn fixture(name: &str, chain: &str, ns: u64, config: u8) -> Fixture {
    let digest = |hex: &str| hex::decode(hex).unwrap().try_into().unwrap();
    let genesis = dormant_native_genesis_envelope_v3_ns(chain, ns).unwrap();
    let binding = ChainBindingV3::new(chain, digest(&genesis.hash)).unwrap();
    let path = std::env::temp_dir().join(format!("pulsedag-gd08-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    Fixture {
        path,
        genesis,
        pin: D8StartupPin::new(
            binding,
            digest("70347c83b67766b02625b5d289c86b4b654600e40d6f2d925cc3f94eab150783"),
            digest("bae71ee5ef63b7321725a516a1fbe81dc095787b2676572e2995d34fe9dae37c"),
            [config; 32],
            ns,
        )
        .unwrap(),
        profile: CpuProfile::new(chain).unwrap(),
    }
}

pub(super) fn authenticate(pin: &D8StartupPin) -> AuthenticatedD8Startup<'_> {
    let seed = [73; 32];
    let ed = ed25519_dalek::SigningKey::from_bytes(&seed)
        .verifying_key()
        .to_bytes();
    let (pq, secret) = ml_dsa_65::keygen_from_seed(&[89; 32]);
    let signature = sign_hybrid(&seed, &secret, pin.payload()).unwrap();
    pin.authenticate(pin.payload(), &ed, &pq, &signature)
        .unwrap()
}

/// Build and solve on the current state without submitting.
pub(super) fn mine(
    journal: &Gd08JournalV3<'_>,
    fixture: &Fixture,
    binding: &ChainBindingV3,
    parents: &[&BlockEnvelopeV3],
    miner: u8,
) -> BlockEnvelopeV3 {
    let height = 1 + parents.iter().map(|p| p.header.height).max().unwrap();
    let time = 500_000_000 + parents.iter().map(|p| p.header.timestamp_ns).max().unwrap();
    let address = pq_address_from_commitment_v1(&[miner; 32]);
    let claim = build_dormant_hybrid_reward_claim_v3(&address, height, binding).unwrap();
    let mut block = journal
        .draft(
            &journal.base().unwrap(),
            parents.iter().map(|parent| parent.hash.clone()).collect(),
            time,
            vec![claim],
        )
        .unwrap();
    let nonce = {
        let job = fixture
            .profile
            .prepare(&block.header, block.header.difficulty)
            .unwrap();
        (0..4_096).find(|nonce| job.meets_target(*nonce)).unwrap()
    };
    block.header.nonce = nonce;
    block.hash = compute_block_hash_v3(&block.header, &block.chain_id).unwrap();
    block
}

pub(super) fn rows(journal: &Gd08JournalV3<'_>) -> Vec<(Vec<u8>, Vec<u8>)> {
    journal
        .db
        .iterator(IteratorMode::Start)
        .map(|row| {
            let (key, value) = row.unwrap();
            (key.to_vec(), value.to_vec())
        })
        .collect()
}

pub(super) fn chain_id() -> String {
    "ac".repeat(32)
}

#[test]
fn branches_merges_and_reorganizations_survive_reopening() {
    let fixture = fixture("reopen", &chain_id(), NS, 3);
    let startup = authenticate(&fixture.pin);
    let binding = startup.binding();
    let reopen =
        || Gd08JournalV3::open(&fixture.path, &startup, &fixture.profile, &fixture.genesis);
    assert!(reopen().is_err());
    let journal =
        Gd08JournalV3::create(&fixture.path, &startup, &fixture.profile, &fixture.genesis).unwrap();
    assert!(
        Gd08JournalV3::create(&fixture.path, &startup, &fixture.profile, &fixture.genesis).is_err()
    );
    let go = |journal: &Gd08JournalV3<'_>, parents: &[&BlockEnvelopeV3], miner| {
        let block = mine(journal, &fixture, binding, parents, miner);
        let receipt = journal.accept(&block).unwrap();
        (block, receipt)
    };
    let genesis = &fixture.genesis;
    let (a1, first) = go(&journal, &[genesis], 1);
    assert!(first.selected && !first.reorganized);
    let (b1, _) = go(&journal, &[genesis], 2);
    let (b2, _) = go(&journal, &[&b1], 2);
    let (a2, _) = go(&journal, &[&a1], 1);
    let (a3, _) = go(&journal, &[&a2], 1);
    let (b3, _) = go(&journal, &[&b2], 2);
    let (b4, _) = go(&journal, &[&b3], 2);
    assert_eq!(journal.base().unwrap().tip, b4.hash);
    let before = (journal.base().unwrap(), rows(&journal));
    drop(journal);

    let journal = reopen().unwrap();
    assert_eq!((journal.base().unwrap(), rows(&journal)), before);
    // A peer can follow the order of acceptance, which a replay keeps.
    let order = [&a1, &b1, &b2, &a2, &a3, &b3, &b4].map(|block| block.hash.clone());
    assert_eq!(journal.accepted_since(0, 9).unwrap(), (7, order.to_vec()));
    assert_eq!(
        journal.accepted_since(2, 3).unwrap(),
        (7, order[2..5].to_vec())
    );
    assert_eq!(journal.accepted_since(8, 9).unwrap(), (7, vec![]));
    let unknown = "ab".repeat(32);
    let asked = vec![unknown.clone(), order[6].clone(), genesis.hash.clone()];
    assert_eq!(
        journal.missing(asked).unwrap(),
        std::slice::from_ref(&unknown)
    );
    assert_eq!(journal.body(&order[3]).unwrap().unwrap().hash, a2.hash);
    assert!(journal.body(&unknown).unwrap().is_none());
    let (a4, side) = go(&journal, &[&a3], 1);
    // The journal accepted a4, but wallet reads must still use b4's ledger.
    assert!(!side.selected);
    let (base, (generation, root, totals)) = journal
        .read_with_base(|generation, ledger| {
            let root = ledger.state_root();
            (generation, root, ledger.totals())
        })
        .unwrap();
    assert_eq!(base, journal.base().unwrap());
    assert_eq!(base.generation, 8);
    assert_eq!(base.tip, b4.hash);
    assert_eq!(generation, base.generation);
    assert_eq!(root, base.state_root);
    assert_eq!(totals, base.totals);

    let (a5, switched) = go(&journal, &[&a4], 1);
    assert!(switched.selected && switched.reorganized);
    let (base, root) = journal
        .read_with_base(|_, ledger| ledger.state_root())
        .unwrap();
    assert_eq!(base.generation, 9);
    assert_eq!(base.tip, a5.hash);
    assert_eq!(root, base.state_root);
    let (merge, merged) = go(&journal, &[&a5, &b4], 3);
    assert!(merged.selected && !merged.reorganized);
    let base = journal.base().unwrap();
    assert_eq!((base.generation, &base.tip), (10, &merge.hash));
    // Four blue rivals fit K=32, so all ten positions are eligible.
    assert_eq!(base.totals.score, 10);
    assert_eq!(base.totals.issued, base.totals.reserved);
    let kept = rows(&journal);
    drop(journal);
    let journal = reopen().unwrap();
    assert_eq!((journal.base().unwrap(), rows(&journal)), (base, kept));
    drop(journal);
    fs::remove_dir_all(&fixture.path).unwrap();
}

#[test]
fn stale_or_invalid_proposals_leave_no_rows() {
    let fixture = fixture("stale", &chain_id(), NS, 3);
    let startup = authenticate(&fixture.pin);
    let binding = startup.binding();
    let journal =
        Gd08JournalV3::create(&fixture.path, &startup, &fixture.profile, &fixture.genesis).unwrap();
    let base = journal.base().unwrap();
    let ours = mine(&journal, &fixture, binding, &[&fixture.genesis], 1);
    let theirs = mine(&journal, &fixture, binding, &[&fixture.genesis], 2);
    journal.submit(&base, &theirs).unwrap();
    let kept = (journal.base().unwrap(), rows(&journal));

    assert_eq!(journal.submit(&base, &ours), Err(Gd08JournalError::Stale));
    assert_eq!(
        journal.draft(&base, vec![], NS + 1, vec![]).unwrap_err(),
        Gd08JournalError::Stale
    );
    let mut wrong = ours.clone();
    wrong.header.state_root = "44".repeat(32);
    wrong.hash = compute_block_hash_v3(&wrong.header, &wrong.chain_id).unwrap();
    for bad in [&wrong, &theirs] {
        assert!(matches!(
            journal.accept(bad),
            Err(Gd08JournalError::Rejected(_))
        ));
    }
    assert_eq!((journal.base().unwrap(), rows(&journal)), kept);
    // The same block is still welcome as a sibling.
    journal.accept(&ours).unwrap();
    assert_eq!(journal.base().unwrap().generation, 2);
    drop(journal);
    fs::remove_dir_all(&fixture.path).unwrap();
}

/// Whether or not an interrupted batch reached the disk, the writer closes and a reopen
/// finds one complete generation.
#[test]
fn an_uncertain_write_closes_the_writer_until_it_is_replayed() {
    for reached_disk in [false, true] {
        let fixture = fixture(&format!("torn-{reached_disk}"), &chain_id(), NS, 3);
        let startup = authenticate(&fixture.pin);
        let journal =
            Gd08JournalV3::create(&fixture.path, &startup, &fixture.profile, &fixture.genesis)
                .unwrap();
        let genesis = &fixture.genesis;
        let block = mine(&journal, &fixture, startup.binding(), &[genesis], 1);
        let failed = journal.commit(None, &block, |db, body, head| {
            if reached_disk {
                write(db, body, head)?;
            }
            Err("injected".into())
        });
        assert_eq!(
            failed,
            Err(Gd08JournalError::Unavailable("injected".into()))
        );
        assert!(matches!(
            journal.base(),
            Err(Gd08JournalError::Unavailable(_))
        ));
        assert!(matches!(
            journal.read_with_base(|_, _| ()),
            Err(Gd08JournalError::Unavailable(_))
        ));
        assert!(matches!(
            journal.accept(&block),
            Err(Gd08JournalError::Unavailable(_))
        ));
        drop(journal);
        let journal =
            Gd08JournalV3::open(&fixture.path, &startup, &fixture.profile, genesis).unwrap();
        assert_eq!(journal.base().unwrap().generation, u64::from(reached_disk));
        assert_eq!(journal.accept(&block).is_ok(), !reached_disk);
        drop(journal);
        fs::remove_dir_all(&fixture.path).unwrap();
    }
}

#[test]
fn altered_storage_and_other_startups_are_refused() {
    let fixture_a = fixture("altered", &chain_id(), NS, 3);
    let startup = authenticate(&fixture_a.pin);
    let binding = startup.binding();
    let genesis = &fixture_a.genesis;
    let open = || Gd08JournalV3::open(&fixture_a.path, &startup, &fixture_a.profile, genesis);
    let journal =
        Gd08JournalV3::create(&fixture_a.path, &startup, &fixture_a.profile, genesis).unwrap();
    let first = mine(&journal, &fixture_a, binding, &[genesis], 1);
    journal.accept(&first).unwrap();
    let second = mine(&journal, &fixture_a, binding, &[&first], 1);
    journal.accept(&second).unwrap();
    let good = rows(&journal);
    drop(journal);

    let store = fixture_a.path.join(STORE);
    let restore = |changes: &[(&[u8], Option<&[u8]>)]| {
        let db = DB::open(&Options::default(), &store).unwrap();
        for (key, _) in db.iterator(IteratorMode::Start).map(Result::unwrap) {
            db.delete(key).unwrap();
        }
        for (key, value) in &good {
            db.put(key, value).unwrap();
        }
        for (key, value) in changes {
            match value {
                Some(value) => db.put(key, value).unwrap(),
                None => db.delete(key).unwrap(),
            }
        }
    };
    let (one, two) = (body_key(1), body_key(2));
    let mut richer: Value = serde_json::from_slice(&good.last().unwrap().1).unwrap();
    richer["balance"] = 1.into();
    let richer = serde_json::to_vec(&richer).unwrap();
    let spaced = [good[0].1.as_slice(), b" "].concat();
    type Change<'a> = (&'a [u8], Option<&'a [u8]>);
    let cases: Vec<Vec<Change<'_>>> = vec![
        vec![(HEAD_KEY, None)],
        vec![(HEAD_KEY, Some(&richer))],
        vec![(one.as_bytes(), None)],
        vec![(two.as_bytes(), None)],
        vec![(one.as_bytes(), Some(&spaced))],
        vec![
            (one.as_bytes(), Some(&good[1].1)),
            (two.as_bytes(), Some(&good[0].1)),
        ],
        vec![(b"zzz", Some(b"1"))],
    ];
    for case in &cases {
        restore(case);
        assert!(open().is_err());
    }
    restore(&[]);
    // Same chain, genesis and bodies under another signed configuration.
    let other = fixture("altered-other", &chain_id(), NS, 4);
    let foreign = authenticate(&other.pin);
    assert!(
        matches!(Gd08JournalV3::open(&fixture_a.path, &foreign, &fixture_a.profile, genesis),
            Err(error) if error.contains("head differs"))
    );
    let journal = open().unwrap();
    // Storage altered under a running writer closes it before the next commit.
    journal.db.put(HEAD_KEY, &richer).unwrap();
    let third = mine(&journal, &fixture_a, binding, &[&second], 1);
    assert!(matches!(
        journal.accept(&third),
        Err(Gd08JournalError::Unavailable(_))
    ));
    drop(journal);
    fs::remove_dir_all(&fixture_a.path).unwrap();
}

/// The independent Python history through the durable writer: a K=32 merge with red
/// blocks, two maturities and a signed spend, reopened before and after the spend.
#[test]
#[ignore = "requires the Python K=32 settlement exchange"]
fn k32_settlement_exchange_survives_the_durable_writer() {
    let source = std::env::var("PULSEDAG_K32_EXCHANGE").unwrap();
    let blocks: Vec<BlockEnvelopeV3> = serde_json::from_slice(&fs::read(source).unwrap()).unwrap();
    let pins: Value = serde_json::from_str(include_str!(
        "../../../../docs/fixtures/pulsehash_v1_1_k32_settlement.json"
    ))
    .unwrap();
    let chain = pins["chain"].as_str().unwrap();
    let fixture = fixture("k32", chain, pins["start"].as_u64().unwrap(), 3);
    let startup = authenticate(&fixture.pin);
    let genesis = &fixture.genesis;
    let mut journal =
        Gd08JournalV3::create(&fixture.path, &startup, &fixture.profile, genesis).unwrap();
    for (at, block) in blocks.iter().enumerate() {
        if at + 1 == blocks.len() {
            drop(journal);
            journal =
                Gd08JournalV3::open(&fixture.path, &startup, &fixture.profile, genesis).unwrap();
        }
        journal.accept(block).unwrap();
    }
    let base = journal.base().unwrap();
    drop(journal);
    let journal = Gd08JournalV3::open(&fixture.path, &startup, &fixture.profile, genesis).unwrap();
    assert_eq!(journal.base().unwrap(), base);
    let edge = &pins["edges"][2];
    assert_eq!(base.generation, blocks.len() as u64);
    assert_eq!(edge["tip"], base.tip);
    assert_eq!(edge["root"], base.state_root);
    assert_eq!(edge["score"], base.totals.score);
    assert_eq!(edge["issued"], base.totals.issued);
    assert_eq!(edge["reserved"], base.totals.reserved);
    assert_eq!(edge["balance"], base.totals.balance);
    assert_eq!(edge["fees"], base.totals.fees);
    drop(journal);
    fs::remove_dir_all(&fixture.path).unwrap();
}
