//! Use the two pinned matrix Q64 D=8 histories for the offline frame exchange.
//! The fixture index and expected targets are independent of the database.

use super::{COMPLETE, MAX_BLOCK, PREFIX};
use crate::PulseHashHybridEnvelopeFrame as Frame;
use pulsedag_core::{
    block_envelope_v3::{BlockEnvelopeV3, DormantNativeHybridBodyBudgetV3},
    pow_v3::pulsehash_cpu_study::CpuProfile,
    tx_v3::{compute_wtxid_v3, ChainBindingV3},
};

const BUDGET: DormantNativeHybridBodyBudgetV3 =
    DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS;

#[derive(serde::Deserialize)]
struct Pins {
    control: bool,
    precision: u8,
    chain: String,
    genesis: String,
    checkpoint: String,
    bits: [u32; 32],
    spends: Vec<[String; 2]>,
    tip: String,
}

pub(super) struct History {
    pins: Pins,
    profile: CpuProfile,
    binding: ChainBindingV3,
}

impl History {
    pub(super) fn for_index(index: usize) -> Option<Self> {
        // Indices 0..8 are D=2 controls, with their original raw envelopes.
        let row = index.checked_sub(8)?;
        let mut cases: Vec<Pins> = serde_json::from_str(include_str!(
            "../../../../docs/fixtures/pulsehash_v1_1_mixed_d8.json"
        ))
        .unwrap();
        assert_eq!(cases.len(), 2);
        let pins = cases.swap_remove(row);
        assert!(!pins.control);
        assert_eq!(pins.precision, 64);
        let genesis = hex::decode(&pins.genesis).unwrap().try_into().unwrap();
        let binding = ChainBindingV3::new(pins.chain.clone(), genesis).unwrap();
        let profile = CpuProfile::new(&pins.chain).unwrap();
        Some(Self {
            pins,
            profile,
            binding,
        })
    }

    pub(super) fn encode(&self, slot: u8, exported: &[u8]) -> Vec<u8> {
        // Only the local core fixture exporter supplies these typed candidates.
        let block: BlockEnvelopeV3 = serde_json::from_slice(exported).unwrap();
        assert_eq!(serde_json::to_vec(&block).unwrap(), exported);
        let bits = self.pins.bits[usize::from(slot - 1)];
        let raw = Frame::decode_verified(exported, &self.profile, &self.binding, bits, BUDGET);
        assert!(raw.is_err());
        let frame = Frame::encode_verified(&block, &self.profile, &self.binding, bits, BUDGET);
        let bytes = frame.unwrap();
        assert!(bytes.len() <= MAX_BLOCK);
        bytes
    }

    pub(super) fn recover(&self, frames: &[Vec<u8>]) -> Vec<Vec<u8>> {
        assert_eq!(frames.len(), usize::from(COMPLETE - PREFIX));
        let mut parent = self.pins.checkpoint.clone();
        let mut restored = Vec::new();
        // Both histories have two suffix spends, even though their prefixes
        // differ. The independently generated pairs bind both txid and wtxid.
        let tail = &self.pins.spends[self.pins.spends.len() - 2..];
        let mut spends = tail.iter();
        for (slot, bytes) in (PREFIX + 1..=COMPLETE).zip(frames) {
            let bits = self.pins.bits[usize::from(slot - 1)];
            let frame = Frame::decode_verified(bytes, &self.profile, &self.binding, bits, BUDGET);
            let frame = frame.unwrap();
            let block = frame.envelope();
            let parents = block.header.parents.as_slice();
            assert_eq!(parents, std::slice::from_ref(&parent));
            parent.clone_from(&block.hash);
            if slot == 17 || slot == 32 {
                assert_eq!(block.transactions.len(), 2);
                let spend = &block.transactions[1];
                let [txid, wtxid] = spends.next().unwrap();
                assert_eq!(&spend.txid, txid);
                let witness = compute_wtxid_v3(spend, &self.binding).unwrap();
                assert_eq!(&witness, wtxid);
            } else {
                assert_eq!(block.transactions.len(), 1);
            }
            restored.push(serde_json::to_vec(block).unwrap());
        }
        assert!(spends.next().is_none());
        assert_eq!(parent, self.pins.tip);
        restored
    }
}
