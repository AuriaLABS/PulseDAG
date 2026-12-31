//! Provenance rows outside memory.
//!
//! Provenance only grows, and nearly every spend asks for recent rows. A writer may
//! therefore keep the rows below its finality point elsewhere. A row in memory always
//! replaces the stored one, so stored rows never change under a state that uses them.
//!
//! Each stored row carries a short checksum over its key and value. It finds damage and
//! exchanged rows, not an attacker who can write to the store, and not a missing row.

use sha2::{Digest, Sha256};

use super::{OutPoint, PulseError, Utxo};

const DOMAIN: &[u8] = b"PulseDAG:gd08-provenance:v1";
const CHECK: usize = 8;

/// Rows by key, as given out by a checkpoint.
pub type StoredRowsV3 = Vec<(Vec<u8>, Vec<u8>)>;

/// Where rows are read that are no longer in memory.
pub trait ProvenanceStoreV3: std::fmt::Debug + Send + Sync {
    /// An error means that the row could not be read, not that there is none.
    fn row(&self, key: &[u8]) -> Result<Option<Vec<u8>>, String>;
}

fn storage(reason: impl std::fmt::Display) -> PulseError {
    PulseError::StorageError(format!("spend provenance: {reason}"))
}

/// The part of a key that tells the four tables apart.
#[derive(Clone, Copy)]
pub(super) enum Table {
    Record = 1,
    UnpaidClaim = 2,
    Carriers = 3,
    Unsettled = 4,
}

pub(super) fn coin_key(table: Table, outpoint: &OutPoint) -> Vec<u8> {
    let mut key = id_key(table, &outpoint.txid);
    key.extend(outpoint.index.to_be_bytes());
    key
}

pub(super) fn id_key(table: Table, id: &str) -> Vec<u8> {
    let mut key = vec![table as u8];
    put_text(&mut key, id);
    key
}

/// 64 lowercase hex digits take 33 bytes, anything else its length and itself.
fn put_text(out: &mut Vec<u8>, text: &str) {
    match hex::decode(text) {
        Ok(raw) if raw.len() == 32 && hex::encode(&raw) == text => {
            out.push(1);
            out.extend(raw);
        }
        _ => {
            out.push(0);
            out.extend((text.len() as u64).to_le_bytes());
            out.extend(text.as_bytes());
        }
    }
}

/// Reads what the functions above wrote.
pub(super) struct Reader<'b>(&'b [u8]);

impl<'b> Reader<'b> {
    fn take(&mut self, count: usize) -> Option<&'b [u8]> {
        let (head, tail) = self.0.split_at_checked(count)?;
        self.0 = tail;
        Some(head)
    }

    fn number(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn text(&mut self) -> Option<String> {
        match self.take(1)? {
            [1] => self.take(32).map(hex::encode),
            [0] => {
                let length = usize::try_from(self.number()?).ok()?;
                String::from_utf8(self.take(length)?.to_vec()).ok()
            }
            _ => None,
        }
    }
}

/// One value of a table.
pub(super) trait Row: Sized {
    fn write(&self, out: &mut Vec<u8>);
    fn read(outpoint: Option<&OutPoint>, from: &mut Reader<'_>) -> Option<Self>;
}

impl Row for Utxo {
    fn write(&self, out: &mut Vec<u8>) {
        out.extend(self.amount.to_le_bytes());
        out.extend(self.height.to_le_bytes());
        out.push(u8::from(self.coinbase));
        put_text(out, &self.address);
    }

    fn read(outpoint: Option<&OutPoint>, from: &mut Reader<'_>) -> Option<Self> {
        Some(Self {
            outpoint: outpoint?.clone(),
            amount: from.number()?,
            height: from.number()?,
            coinbase: match from.take(1)? {
                [0] => false,
                [1] => true,
                _ => return None,
            },
            address: from.text()?,
        })
    }
}

impl Row for Vec<String> {
    fn write(&self, out: &mut Vec<u8>) {
        self.iter().for_each(|text| put_text(out, text));
    }

    fn read(_: Option<&OutPoint>, from: &mut Reader<'_>) -> Option<Self> {
        let mut all = Vec::new();
        while !from.0.is_empty() {
            all.push(from.text()?);
        }
        Some(all)
    }
}

impl Row for bool {
    fn write(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }

    fn read(_: Option<&OutPoint>, from: &mut Reader<'_>) -> Option<Self> {
        Some(from.take(1)? == [1])
    }
}

fn checksum(key: &[u8], value: &[u8]) -> [u8; 32] {
    Sha256::new_with_prefix(DOMAIN)
        .chain_update((key.len() as u64).to_le_bytes())
        .chain_update(key)
        .chain_update(value)
        .finalize()
        .into()
}

pub(super) fn encode(key: &[u8], row: &impl Row) -> Vec<u8> {
    let mut out = Vec::new();
    row.write(&mut out);
    let check = checksum(key, &out);
    out.extend(&check[..CHECK]);
    out
}

pub(super) fn load<R: Row>(
    store: &dyn ProvenanceStoreV3,
    key: &[u8],
    outpoint: Option<&OutPoint>,
) -> Result<Option<R>, PulseError> {
    let Some(bytes) = store.row(key).map_err(storage)? else {
        return Ok(None);
    };
    let row = bytes
        .split_last_chunk::<CHECK>()
        .filter(|(value, check)| checksum(key, value)[..CHECK] == check[..])
        .and_then(|(value, _)| {
            let mut reader = Reader(value);
            R::read(outpoint, &mut reader).filter(|_| reader.0.is_empty())
        });
    row.map(Some).ok_or_else(|| storage("damaged row"))
}

/// The next value of the running digest: `before` and then every changed row, by key.
/// It depends on the canonical order alone, and not on where the rows are kept.
pub(super) fn extend_digest(before: [u8; 32], rows: &StoredRowsV3) -> [u8; 32] {
    let mut digest = Sha256::new_with_prefix(DOMAIN);
    digest.update(before);
    for (key, value) in rows {
        for part in [key, value] {
            digest.update((part.len() as u64).to_le_bytes());
            digest.update(part);
        }
    }
    digest.finalize().into()
}

#[cfg(any(test, feature = "pulsehash-study"))]
pub(super) fn parse_digest(text: &str) -> Result<[u8; 32], PulseError> {
    hex::decode(text)
        .ok()
        .and_then(|raw| raw.try_into().ok())
        .ok_or_else(|| super::reject("malformed provenance digest"))
}
