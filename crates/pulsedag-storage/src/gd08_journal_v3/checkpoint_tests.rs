use super::{
    checkpoint::{id_key, MANIFEST_KEY},
    tests::{authenticate, chain_id, fixture, mine, rows, Fixture, NS},
    *,
};
use serde_json::Value;
use std::fs;

/// Small enough that a short history has blocks below its finality point.
const SHORT: Depths = (4, 10);

fn open<'a>(
    fixture: &'a Fixture,
    startup: &'a AuthenticatedD8Startup<'_>,
    replay: bool,
) -> Result<Gd08JournalV3<'a>, String> {
    let genesis = &fixture.genesis;
    Gd08JournalV3::open_with(
        &fixture.path,
        startup,
        &fixture.profile,
        genesis,
        SHORT,
        replay,
    )
}

fn grow(
    journal: &Gd08JournalV3<'_>,
    fixture: &Fixture,
    binding: &ChainBindingV3,
    blocks: &mut Vec<BlockEnvelopeV3>,
    count: usize,
) {
    for _ in 0..count {
        let tip = journal.base().unwrap().tip;
        let tip = journal.body(&tip).unwrap().unwrap();
        // Every third block has a sibling, which the next one merges.
        let mut parents = vec![&tip];
        let sibling = blocks
            .last()
            .filter(|last| last.hash != tip.hash && last.header.parents == tip.header.parents);
        parents.extend(sibling);
        let block = mine(journal, fixture, binding, &parents, 1);
        journal.accept(&block).unwrap();
        blocks.push(block);
        if blocks.len().is_multiple_of(3) {
            let twin = mine(journal, fixture, binding, &[&tip], 2);
            // Only a sibling if its parents are the same.
            if twin.header.parents == blocks.last().unwrap().header.parents {
                journal.accept(&twin).unwrap();
                blocks.push(twin);
            }
        }
    }
}

#[test]
fn a_node_reopens_from_its_own_checkpoint_and_can_still_replay_everything() {
    let fixture = fixture("checkpoint", &chain_id(), NS, 3);
    let startup = authenticate(&fixture.pin);
    let binding = startup.binding();
    let genesis = &fixture.genesis;
    let mut journal =
        Gd08JournalV3::create_with(&fixture.path, &startup, &fixture.profile, genesis, SHORT)
            .unwrap();
    let mut blocks = Vec::new();
    grow(&journal, &fixture, binding, &mut blocks, 6);
    // The finality point is still genesis.
    assert_eq!(journal.checkpoint(1).unwrap(), None);
    let mut made = Vec::new();
    for round in 0..4 {
        grow(&journal, &fixture, binding, &mut blocks, 9);
        let before = journal.base().unwrap();
        assert_eq!(journal.checkpoint(1_000).unwrap(), None);
        made.push(journal.checkpoint(5).unwrap().unwrap());
        // Same published state, and work goes on without a restart.
        assert_eq!(journal.base().unwrap(), before);
        assert_eq!(journal.checkpoint(5).unwrap(), None);
        grow(&journal, &fixture, binding, &mut blocks, 2);
        let kept = (journal.base().unwrap(), rows(&journal));
        drop(journal);
        let ids: Vec<BlockId> = blocks.iter().map(|block| block.hash.clone()).collect();
        for replay in [false, true, false] {
            let journal = open(&fixture, &startup, replay).unwrap();
            assert_eq!((journal.base().unwrap(), rows(&journal)), kept, "{round}");
            // Peers still get the whole history, in the same order.
            assert_eq!(
                journal.accepted_since(0, ids.len() + 1).unwrap(),
                (ids.len() as u64, ids.clone())
            );
            assert!(journal.missing(ids.clone()).unwrap().is_empty());
            for block in blocks.iter().chain([genesis]) {
                let body = journal.body(&block.hash).unwrap().unwrap();
                assert_eq!(encode_body(&body), encode_body(block));
            }
            let state = journal.state.lock().unwrap();
            let chain = &state.as_ref().unwrap().chain;
            // Memory forgot the oldest one, also while it was replayed.
            assert!(chain.body(&ids[0]).is_none());
        }
        journal = open(&fixture, &startup, false).unwrap();
        // An old block, or a new one on it, is not a missing parent.
        assert_eq!(
            journal.accept(&blocks[1]),
            Err(Gd08JournalError::BelowFinality)
        );
        let mut late = blocks[1].clone();
        late.header.nonce += 1;
        assert_eq!(journal.accept(&late), Err(Gd08JournalError::BelowFinality));
        late.header.parents = vec!["ab".repeat(32)];
        assert_eq!(journal.accept(&late), Err(Gd08JournalError::MissingParent));
    }
    assert!(made.windows(2).all(|pair| pair[0] < pair[1]));
    // A node that never made a checkpoint ends in the same state.
    let published = journal.base().unwrap();
    drop(journal);
    let other = Fixture {
        path: fixture.path.with_extension("plain"),
        ..super::tests::fixture("checkpoint-plain", &chain_id(), NS, 3)
    };
    let _ = fs::remove_dir_all(&other.path);
    let plain =
        Gd08JournalV3::create_with(&other.path, &startup, &other.profile, genesis, SHORT).unwrap();
    for block in &blocks {
        plain.accept(block).unwrap();
    }
    assert_eq!(plain.base().unwrap(), published);
    drop(plain);
    fs::remove_dir_all(&other.path).unwrap();
    fs::remove_dir_all(&fixture.path).unwrap();
}

#[test]
fn a_damaged_or_interrupted_checkpoint_is_refused_and_the_blocks_remain() {
    let fixture = fixture("checkpoint-damage", &chain_id(), NS, 3);
    let startup = authenticate(&fixture.pin);
    let binding = startup.binding();
    let genesis = &fixture.genesis;
    let journal =
        Gd08JournalV3::create_with(&fixture.path, &startup, &fixture.profile, genesis, SHORT)
            .unwrap();
    let mut blocks = Vec::new();
    grow(&journal, &fixture, binding, &mut blocks, 16);
    let before = (journal.base().unwrap(), rows(&journal));
    // Nothing reached the disk: the writer closes, and the old rows still open.
    assert!(journal
        .write_checkpoint(1, |_, _| Err("injected".into()))
        .is_err());
    assert!(journal.base().is_err());
    drop(journal);
    let journal = open(&fixture, &startup, false).unwrap();
    assert_eq!((journal.base().unwrap(), rows(&journal)), before);
    // Everything reached the disk but the writer was told otherwise.
    let written = journal.write_checkpoint(1, |db, batch| {
        db.write(batch).unwrap();
        Err("injected".into())
    });
    assert!(written.is_err() && journal.base().is_err());
    drop(journal);
    let journal = open(&fixture, &startup, false).unwrap();
    assert_eq!(journal.base().unwrap(), before.0);
    grow(&journal, &fixture, binding, &mut blocks, 1);
    let good = rows(&journal);
    drop(journal);

    let store = fixture.path.join(STORE);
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
    let find = |start: &str| {
        let at = good
            .iter()
            .position(|(key, _)| key.starts_with(start.as_bytes()));
        &good[at.unwrap()]
    };
    let chunk = find("checkpoint/0");
    let mut value: Value = serde_json::from_slice(&chunk.1).unwrap();
    // The owner of a reward that no block above the point spends or releases.
    let pending = value["ledger"]["pending"].as_array_mut().unwrap();
    pending.last_mut().unwrap()[1]["address"] = "changed".into();
    let changed = serde_json::to_vec(&value).unwrap();
    let manifest = find("checkpoint/manifest");
    let mut value: Value = serde_json::from_slice(&manifest.1).unwrap();
    value["later"].as_array_mut().unwrap().pop();
    let shorter = serde_json::to_vec(&value).unwrap();
    let first = id_key(1);
    let last = body_key(good.iter().filter(|(k, _)| k.starts_with(b"body/")).count() as u64);
    let one = body_key(1);
    type Change<'a> = (&'a [u8], Option<&'a [u8]>);
    let cases: Vec<Vec<Change<'_>>> = vec![
        vec![(&chunk.0, None)],
        vec![(&chunk.0, Some(&changed))],
        vec![(MANIFEST_KEY, None)],
        vec![(MANIFEST_KEY, Some(&shorter))],
        vec![(first.as_bytes(), None)],
        vec![(first.as_bytes(), Some(b"00"))],
        vec![(last.as_bytes(), None)],
        vec![(one.as_bytes(), None)],
        vec![(b"checkpoint/zzz", Some(b"1"))],
        vec![(HEAD_KEY, Some(&before.1.last().unwrap().1))],
    ];
    for (at, case) in cases.iter().enumerate() {
        restore(case);
        assert!(open(&fixture, &startup, true).is_err(), "replay {at}");
        // An ID below the point is not compared with its body when opening.
        let quick = open(&fixture, &startup, false);
        if at == 5 {
            let journal = quick.unwrap();
            assert!(matches!(
                journal.body("00"),
                Err(Gd08JournalError::Unavailable(_))
            ));
        } else {
            assert!(quick.is_err(), "checkpoint {at}");
        }
    }
    // Provenance rows are compared by a full replay, and one by one when they are read.
    let row = find("provenance/");
    let mut flipped = row.1.clone();
    flipped[0] ^= 1;
    for change in [
        (&row.0[..], None),
        (&row.0[..], Some(&flipped[..])),
        (b"provenance/zzz", Some(&b"1"[..])),
    ] {
        restore(&[change]);
        assert!(open(&fixture, &startup, true).is_err());
        let journal = open(&fixture, &startup, false).unwrap();
        assert_eq!(journal.base().unwrap().generation, blocks.len() as u64);
    }
    // A row that cannot be read while work is built closes the writer; bad work does not.
    restore(&[]);
    let journal = open(&fixture, &startup, false).unwrap();
    let base = journal.base().unwrap();
    let bad = |_: &mut Gd08ChainV3<'_>| Err(PulseError::InvalidBlock("bad work".into()));
    let unread = |_: &mut Gd08ChainV3<'_>| Err(PulseError::StorageError("unread row".into()));
    assert!(matches!(
        journal.build(&base, bad),
        Err(Gd08JournalError::Rejected(_))
    ));
    assert_eq!(journal.base().unwrap(), base);
    assert!(matches!(
        journal.build(&base, unread),
        Err(Gd08JournalError::Unavailable(_))
    ));
    assert!(journal.base().is_err() && journal.accept(&blocks[0]).is_err());
    drop(journal);
    // They belong to a checkpoint.
    let mut alone: Vec<_> = good
        .iter()
        .filter(|(key, _)| !key.starts_with(b"body/") && !key.starts_with(b"provenance/"))
        .map(|(key, _)| (&key[..], None))
        .collect();
    alone.retain(|(key, _)| *key != HEAD_KEY);
    restore(&alone);
    assert!(open(&fixture, &startup, false).is_err());
    // A damaged old body is found when somebody asks for it, or by a full replay.
    let spaced = [good[0].1.as_slice(), b" "].concat();
    restore(&[(one.as_bytes(), Some(&spaced))]);
    assert!(open(&fixture, &startup, true).is_err());
    let journal = open(&fixture, &startup, false).unwrap();
    assert!(matches!(
        journal.body(&blocks[0].hash),
        Err(Gd08JournalError::Unavailable(_))
    ));
    drop(journal);
    restore(&[]);
    open(&fixture, &startup, true).unwrap();
    fs::remove_dir_all(&fixture.path).unwrap();
}
