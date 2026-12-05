#![no_main]

use libfuzzer_sys::fuzz_target;
use pulsedag_core::tx_v3_bin::{
    decode_transaction_v3_bin, encode_transaction_v3_bin, max_transaction_v3_bin_len,
};

fuzz_target!(|data: &[u8]| {
    let result = decode_transaction_v3_bin(data);
    if data.len() > max_transaction_v3_bin_len() {
        assert!(result.is_err());
    }
    if let Ok(tx) = result {
        let encoded = encode_transaction_v3_bin(&tx).expect("accepted bytes must re-encode");
        assert_eq!(encoded.as_slice(), data);
    }
});
