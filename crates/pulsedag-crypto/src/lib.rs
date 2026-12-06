// ML-DSA-65 and the hybrid AND rule live in pulsedag-core, which owns consensus
// verification (no core -> crypto dependency cycle). Re-exported so existing paths
// such as `pulsedag_crypto::ml_dsa_65` keep working.
use ed25519_dalek::{Signer, SigningKey};
use pulsedag_core::{address_from_public_key, errors::PulseError, types::Address};
pub use pulsedag_core::{hybrid_authorization, ml_dsa_65};

pub mod hybrid_message_signing;
pub mod tx_signing_v3;

pub fn generate_keypair() -> (String, String, Address) {
    let signing_key = SigningKey::generate(&mut rand::rand_core::UnwrapErr(rand::rngs::SysRng));
    let verifying_key = signing_key.verifying_key();
    let private_key = hex::encode(signing_key.to_bytes());
    let public_key = hex::encode(verifying_key.to_bytes());
    let address = address_from_public_key(&public_key);
    (private_key, public_key, address)
}

pub fn sign_message(private_key_hex: &str, message: &[u8]) -> Result<String, PulseError> {
    let bytes = hex::decode(private_key_hex)
        .map_err(|e| PulseError::Internal(format!("private key decode error: {e}")))?;
    let key_bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| PulseError::Internal("invalid private key length".into()))?;
    let signing_key = SigningKey::from_bytes(&key_bytes);
    Ok(hex::encode(signing_key.sign(message).to_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signature, VerifyingKey};

    #[test]
    fn rfc8032_empty_message_signature_is_byte_identical() {
        let secret = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
        let expected = concat!(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
            "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        );
        let public: [u8; 32] =
            hex::decode("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
                .unwrap()
                .try_into()
                .unwrap();
        let signature = sign_message(secret, b"").unwrap();
        assert_eq!(signature, expected);
        let signature_bytes: [u8; 64] = hex::decode(signature).unwrap().try_into().unwrap();
        let signature = Signature::from_bytes(&signature_bytes);
        let key = VerifyingKey::from_bytes(&public).unwrap();
        assert!(key.verify_strict(b"", &signature).is_ok());
        assert!(key.verify_strict(b"changed", &signature).is_err());
    }

    #[test]
    fn generated_keypair_signs_and_rejects_changed_message() {
        let (secret, public, address) = generate_keypair();
        assert_eq!(address, address_from_public_key(&public));
        let public_bytes: [u8; 32] = hex::decode(public).unwrap().try_into().unwrap();
        let key = VerifyingKey::from_bytes(&public_bytes).unwrap();
        let message = b"PulseDAG crypto regression";
        let bytes: [u8; 64] = hex::decode(sign_message(&secret, message).unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let signature = Signature::from_bytes(&bytes);
        assert!(key.verify_strict(message, &signature).is_ok());
        assert!(key.verify_strict(b"other message", &signature).is_err());
        assert!(sign_message("00", message).is_err());
    }
}
