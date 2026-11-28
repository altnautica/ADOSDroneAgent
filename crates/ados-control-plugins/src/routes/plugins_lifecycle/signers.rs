//! `GET /api/plugins/signers`: the extension signer keys this node trusts.
//!
//! Mission Control verifies a GCS-side extension archive against the same
//! keys the node's plugin host enforces, so a fleet that enrols its own
//! signer on its nodes can install its own extensions from Mission Control.
//! Each key is the Ed25519 SubjectPublicKeyInfo DER, base64 (standard
//! alphabet, padded), the encoding a WebCrypto `importKey("spki", ...)` takes.

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use base64::Engine as _;
use schemars::JsonSchema;
use serde::Serialize;

use super::PluginsState;
use super::{Failure, Refusal};

/// The fixed DER prefix of an Ed25519 SubjectPublicKeyInfo (RFC 8410): the
/// sequence, the `id-Ed25519` algorithm identifier and the bit-string header.
/// The 32 raw key bytes follow it.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// One trusted signer on the wire.
#[derive(Debug, Serialize, JsonSchema)]
#[schemars(rename = "PluginSigner")]
pub(crate) struct SignerDto {
    signer_id: String,
    spki_base64: String,
    first_party: bool,
}

/// `{signers: [...]}`: the signer keys this node trusts, sorted by id.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "PluginSigners")]
pub struct SignersDto {
    signers: Vec<SignerDto>,
}

/// The SPKI DER of a raw Ed25519 public key, base64.
pub(crate) fn spki_base64(raw: &[u8; 32]) -> String {
    let mut der = Vec::with_capacity(ED25519_SPKI_PREFIX.len() + raw.len());
    der.extend_from_slice(&ED25519_SPKI_PREFIX);
    der.extend_from_slice(raw);
    base64::engine::general_purpose::STANDARD.encode(der)
}

/// `GET /api/plugins/signers`: every enrolled, unrevoked signer key, sorted by
/// id. A revocation list that cannot be read is a `19
/// revocation_list_unreadable` refusal, never the unfiltered key set.
pub async fn list_signers(State(state): State<PluginsState>) -> Result<Json<SignersDto>, Failure> {
    let signers = state
        .plugins
        .read(|sup| {
            let keys = sup.trusted_signers().map_err(|e| {
                Refusal::new(19, "revocation_list_unreadable", e, StatusCode::FORBIDDEN)
            })?;
            let signers = keys
                .into_iter()
                .map(|(key, first_party)| SignerDto {
                    spki_base64: spki_base64(key.verifying_key.as_bytes()),
                    signer_id: key.signer_id,
                    first_party,
                })
                .collect();
            Ok(SignersDto { signers })
        })
        .await?;
    Ok(Json(signers))
}
