//! Test exchange for a temporary RocksDB journal of a bounded PulseHash fixture.

use rocksdb::{Options, WriteBatch, WriteOptions, DB};
use std::{fs, path::Path};

#[cfg(feature = "pulsehash-study")]
mod hybrid;

const SEAL: &str = "seal";
const GENERATION: &str = "generation";
const CHECKPOINT: &str = "checkpoint";
const SIGNATURE: &str = "signature";
const PREFIX: u8 = 16;
const COMPLETE: u8 = 32;
const MAX_CHECKPOINT: usize = 64 * 1024;
const MAX_BLOCK: usize = 16 * 1024;
const SIGNATURE_BYTES: usize = 64 + pulsedag_core::ml_dsa_65::SIGNATURE_BYTES;

fn take(db: &DB, key: &str, max: usize) -> Result<Vec<u8>, String> {
    let value = db
        .get_pinned(key)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("missing RocksDB record {key}"))?;
    if value.is_empty() || value.len() > max {
        return Err(format!("invalid RocksDB record length for {key}"));
    }
    Ok(value.to_vec())
}

fn commit(db: &DB, batch: WriteBatch) {
    let mut options = WriteOptions::default();
    options.set_sync(true);
    db.write_opt(batch, &options).unwrap();
}

#[derive(Debug, PartialEq, Eq)]
struct Checkpoint {
    seal: Vec<u8>,
    bytes: Vec<u8>,
    signature: Vec<u8>,
}

fn read_checkpoint(db: &DB, seal: &[u8], generation: u8) -> Result<Checkpoint, String> {
    let observed = take(db, SEAL, 256)?;
    if observed != seal {
        return Err("foreign RocksDB identity".to_owned());
    }
    if take(db, GENERATION, 1)? != [generation] {
        return Err("different RocksDB generation".to_owned());
    }
    let bytes = take(db, CHECKPOINT, MAX_CHECKPOINT)?;
    let signature = take(db, SIGNATURE, SIGNATURE_BYTES)?;
    if signature.len() != SIGNATURE_BYTES {
        return Err("invalid RocksDB signature length".to_owned());
    }
    Ok(Checkpoint {
        seal: observed,
        bytes,
        signature,
    })
}

fn suffix(db: &DB) -> Result<Vec<Vec<u8>>, String> {
    (PREFIX + 1..=COMPLETE)
        .map(|slot| take(db, &format!("block-{slot}"), MAX_BLOCK))
        .collect()
}

fn create_journal(path: &Path, source: &Path, seal: &[u8]) {
    let mut options = Options::default();
    options.create_if_missing(true);
    let db = DB::open(&options, path).unwrap();
    let mut batch = WriteBatch::default();
    batch.put(SEAL, seal);
    batch.put(GENERATION, [PREFIX]);
    batch.put(CHECKPOINT, fs::read(source.join(CHECKPOINT)).unwrap());
    batch.put(SIGNATURE, fs::read(source.join(SIGNATURE)).unwrap());
    commit(&db, batch);
}

const BEFORE_WRITE: i32 = 86;
const AFTER_SYNC: i32 = 87;

#[test]
#[ignore = "child process of pulsehash_rocksdb_restart_exchange"]
fn pulsehash_interrupted_writer() {
    let path = std::env::var_os("PULSEHASH_CHILD_DB").unwrap();
    let source = std::env::var_os("PULSEHASH_CHILD_SOURCE").unwrap();
    let source = Path::new(&source);
    let checkpoint = Checkpoint {
        seal: fs::read(source.join(SEAL)).unwrap(),
        bytes: fs::read(source.join(CHECKPOINT)).unwrap(),
        signature: fs::read(source.join(SIGNATURE)).unwrap(),
    };
    let cut = std::env::var("PULSEHASH_CHILD_CUT").unwrap();
    let db = DB::open(&Options::default(), path).unwrap();
    assert_eq!(
        read_checkpoint(&db, &checkpoint.seal, PREFIX).unwrap(),
        checkpoint
    );
    #[cfg(feature = "pulsehash-study")]
    let history = {
        let index = std::env::var("PULSEHASH_CHILD_CASE").unwrap();
        hybrid::History::for_index(index.parse().unwrap())
    };
    let mut batch = WriteBatch::default();
    for slot in (PREFIX + 1..=COMPLETE).rev() {
        let key = format!("block-{slot}");
        let bytes = fs::read(source.join(&key)).unwrap();
        assert!(bytes.len() <= MAX_BLOCK);
        #[cfg(feature = "pulsehash-study")]
        let bytes = match &history {
            Some(case) => case.encode(slot, &bytes),
            None => bytes,
        };
        batch.put(key, bytes);
    }
    batch.put(GENERATION, [COMPLETE]);
    // Exit with a live DB handle so Rust never runs its Drop implementation.
    if cut == "before" {
        std::process::exit(BEFORE_WRITE);
    }
    assert_eq!(cut, "after");
    commit(&db, batch);
    std::process::exit(AFTER_SYNC);
}

fn interrupt_writer(path: &Path, source: &Path, index: usize, cut: &str, expected: i32) {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["pulsehash_interrupted_writer", "--ignored", "--nocapture"])
        .env("PULSEHASH_CHILD_DB", path)
        .env("PULSEHASH_CHILD_SOURCE", source)
        .env("PULSEHASH_CHILD_CUT", cut)
        .env("PULSEHASH_CHILD_CASE", index.to_string())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(expected));
}

// Each negative control is committed to the disposable database, closed and
// reopened before the next verifier sees its bytes.
fn read_negative_controls(
    path: &Path,
    restored: &Path,
    checkpoint: &Checkpoint,
    foreign_source: &Path,
) {
    let mut snapshot = checkpoint.bytes.clone();
    snapshot[10] ^= 1;
    let mut signature = checkpoint.signature.clone();
    signature[64] ^= 1;
    {
        let db = DB::open(&Options::default(), path).unwrap();
        let mut batch = WriteBatch::default();
        batch.put(CHECKPOINT, snapshot);
        batch.put(SIGNATURE, signature);
        batch.put(
            "block-17",
            fs::read(foreign_source.join("block-17")).unwrap(),
        );
        batch.delete("block-18");
        commit(&db, batch);
    }
    let db = DB::open_for_read_only(&Options::default(), path, false).unwrap();
    let partial = suffix(&db).unwrap_err();
    assert_eq!(partial, "missing RocksDB record block-18");
    let corrupted = read_checkpoint(&db, &checkpoint.seal, COMPLETE).unwrap();
    fs::write(restored.join("corrupted-checkpoint"), corrupted.bytes).unwrap();
    fs::write(restored.join("corrupted-signature"), corrupted.signature).unwrap();
    fs::write(
        restored.join("foreign-17"),
        take(&db, "block-17", MAX_BLOCK).unwrap(),
    )
    .unwrap();
}

#[test]
#[ignore = "run scripts/test_pulsehash_rocksdb.py"]
fn pulsehash_rocksdb_restart_exchange() {
    let directory = std::env::var_os("PULSEHASH_ROCKSDB_EXCHANGE").unwrap();
    let directory = Path::new(&directory);
    let input = directory.join("source");
    let output = directory.join("restored");
    let journals = directory.join("journals");
    fs::create_dir(&journals).unwrap();
    for index in 0..10 {
        let name = index.to_string();
        let source = input.join(&name);
        let restored = output.join(&name);
        fs::create_dir(&restored).unwrap();
        // Both D=8 histories share one seal. Substitute the corresponding
        // matrix Q64 D=2 history to isolate the retarget policy change.
        let other = match index {
            8 => 1,
            9 => 5,
            _ => index ^ 1,
        };
        let foreign = input.join(other.to_string());
        let foreign_seal = fs::read(foreign.join(SEAL)).unwrap();
        let seal = fs::read(source.join(SEAL)).unwrap();
        assert_ne!(seal, foreign_seal);
        let path = journals.join(name);

        create_journal(&path, &source, &seal);
        let persisted = {
            let db = DB::open_for_read_only(&Options::default(), &path, false).unwrap();
            assert_eq!(
                read_checkpoint(&db, &foreign_seal, PREFIX).unwrap_err(),
                "foreign RocksDB identity"
            );
            assert_eq!(
                read_checkpoint(&db, &seal, COMPLETE).unwrap_err(),
                "different RocksDB generation"
            );
            assert!(db.get("block-17").unwrap().is_none());
            read_checkpoint(&db, &seal, PREFIX).unwrap()
        };
        interrupt_writer(&path, &source, index, "before", BEFORE_WRITE);
        {
            let db = DB::open(&Options::default(), &path).unwrap();
            assert_eq!(read_checkpoint(&db, &seal, PREFIX).unwrap(), persisted);
            for slot in PREFIX + 1..=COMPLETE {
                assert!(db.get(format!("block-{slot}")).unwrap().is_none());
            }
        }
        interrupt_writer(&path, &source, index, "after", AFTER_SYNC);
        drop(DB::open(&Options::default(), &path).unwrap());
        {
            let db = DB::open_for_read_only(&Options::default(), &path, false).unwrap();
            assert_eq!(read_checkpoint(&db, &seal, COMPLETE).unwrap(), persisted);
            fs::write(restored.join(SEAL), &persisted.seal).unwrap();
            fs::write(restored.join(CHECKPOINT), &persisted.bytes).unwrap();
            fs::write(restored.join(SIGNATURE), &persisted.signature).unwrap();
            let records = suffix(&db).unwrap();
            #[cfg(feature = "pulsehash-study")]
            let records = match hybrid::History::for_index(index) {
                Some(case) => {
                    let recovered = case.recover(&records);
                    println!("PASS D8 hybrid frames {index} slots 17..32 spends 17 and 32");
                    recovered
                }
                None => records,
            };
            for (slot, bytes) in (PREFIX + 1..=COMPLETE).zip(records) {
                let key = format!("block-{slot}");
                assert_eq!(bytes, fs::read(source.join(&key)).unwrap());
                fs::write(restored.join(key), bytes).unwrap();
            }
        }
        println!("PASS interrupted writer {index} before write and after sync");
        read_negative_controls(&path, &restored, &persisted, &foreign);
        println!(
            "PASS RocksDB profile {index}: reopened at 16 and 32 with generation and identity checks"
        );
    }
}
