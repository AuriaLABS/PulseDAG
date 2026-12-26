//! Explicit offline staging profiles. Selection is local, never wire-driven.
//! No failure in D=8 may enter the historical body or proof adapter.

use pulsedag_core::{
    block_envelope_v3::{validate_dormant_native_v3_monetary_body_preflight, BlockEnvelopeV3},
    pow_v3::verify_v3_header_pow,
};

use super::direct_getblock_v1::DirectGetBlockWireError as Error;

#[derive(Debug)]
pub(crate) enum CandidateStaging {
    Historical,
    #[cfg(feature = "pulsehash-study")]
    D8(pulsedag_core::ChainBindingV3),
}

impl CandidateStaging {
    #[cfg(feature = "pulsehash-study")]
    pub(crate) fn authenticated_d8(
        startup: &pulsedag_core::pulsehash_startup_study::AuthenticatedD8Startup<'_>,
    ) -> Self {
        Self::D8(startup.binding().clone())
    }

    pub(crate) fn validate(&self, block: &BlockEnvelopeV3, chain: &str) -> Result<(), Error> {
        match self {
            Self::Historical => {
                validate_dormant_native_v3_monetary_body_preflight(block, chain).map_err(|_| {
                    Error::Invalid("native-v3 reward/body/header commitment invalid")
                })?;
                verify_v3_header_pow(&block.header, chain)
                    .map_err(|_| Error::Invalid("native-v3 KHeavyHash PoW invalid"))?;
            }
            #[cfg(feature = "pulsehash-study")]
            Self::D8(binding) => {
                use pulsedag_core::{
                    block_envelope_v3::{
                        validate_dormant_native_hybrid_witness_envelope_v3,
                        DormantNativeHybridBodyBudgetV3,
                    },
                    pow_v3::{pulsehash_cpu_study::CpuProfile, validate_v3_pow_target},
                    reward_settlement_v3::validate_dormant_hybrid_non_genesis_reward_v3,
                };
                if block.header.height == 0 || block.header.state_root == "00".repeat(32) {
                    return Err(Error::Invalid(
                        "genesis or unsealed state root is not a GetBlock candidate",
                    ));
                }
                if chain != binding.chain_id() {
                    return Err(Error::Invalid("D8 staging identity mismatch"));
                }
                validate_dormant_native_hybrid_witness_envelope_v3(
                    block,
                    binding,
                    DormantNativeHybridBodyBudgetV3::PQ10_PROVISIONAL_T0_500MS,
                )
                .map_err(|_| Error::Invalid("D8 staging witness commitment invalid"))?;
                validate_dormant_hybrid_non_genesis_reward_v3(&block.transactions, binding)
                    .map_err(|_| Error::Invalid("D8 staging reward claim invalid"))?;
                validate_v3_pow_target(block.header.difficulty)
                    .map_err(|_| Error::Invalid("D8 staging compact target invalid"))?;
                // Claimed bits are an anti-junk staging filter ONLY. Missing
                // parents are allowed here. The expected target is still UNKNOWN.
                CpuProfile::new(chain)
                    .and_then(|profile| {
                        profile.verify_header(&block.header, block.header.difficulty)
                    })
                    .map_err(|_| Error::Invalid("D8 staging digest invalid"))?;
            }
        }
        Ok(())
    }
}
