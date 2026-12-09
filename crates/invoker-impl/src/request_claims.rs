// Copyright (c) 2023 - 2026 Restate Software, Inc., Restate GmbH.
// All rights reserved.
//
// Use of this software is governed by the Business Source License
// included in the LICENSE file.
//
// As of the Change Date specified in that file, in accordance with
// the Business Source License, use of this software will be governed
// by the Apache License, Version 2.0.

use std::path::{Path, PathBuf};
use std::time::Duration;

use aws_lc_rs::signature::{ML_DSA_44_SIGNING, PqdsaKeyPair};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;

use restate_clock::WallClock;
use restate_types::config::RequestClaimsOptions;

/// Signature length of ML-DSA-44, see FIPS 204.
const ML_DSA_44_SIGNATURE_LEN: usize = 2420;

/// The claims a handler asks for with the service protocol's `GetRequestClaimsEphemeralCommandMessage`.
#[derive(Debug, Serialize)]
pub(crate) struct RequestClaims<'a> {
    pub invocation_id: &'a str,
    pub service: &'a str,
    pub handler: &'a str,
    /// The key of a virtual object or workflow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<&'a str>,
}

#[derive(Serialize)]
struct SignedRequestClaims<'a> {
    exp: u64,
    iat: u64,
    nbf: u64,
    #[serde(flatten)]
    claims: &'a RequestClaims<'a>,
}

#[derive(Serialize)]
struct JoseHeader<'a> {
    alg: &'static str,
    typ: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    jku: Option<&'a str>,
}

/// Signs [`RequestClaims`] into JWTs with an ML-DSA-44 key.
///
/// This is independent of request identity: it has its own key and its own signature scheme.
/// The tokens have no `aud`, so they can't be used as request identity tokens.
pub(crate) struct RequestClaimsSigner {
    key_pair: PqdsaKeyPair,
    /// The base64url encoded JOSE header, the same for every token.
    encoded_header: String,
    expiration: Duration,
}

impl RequestClaimsSigner {
    pub(crate) fn from_options(
        options: &RequestClaimsOptions,
    ) -> Result<Self, RequestClaimsKeyError> {
        let key_pair = load_key_pair(&options.private_key_pem_file).map_err(|source| {
            RequestClaimsKeyError {
                path: options.private_key_pem_file.clone(),
                source,
            }
        })?;

        let jku = options.public_key_url.as_ref().map(ToString::to_string);
        let header = serde_json::to_vec(&JoseHeader {
            alg: "ML-DSA-44",
            typ: "JWT",
            jku: jku.as_deref(),
        })
        .expect("JOSE header must serialize");

        Ok(Self {
            key_pair,
            encoded_header: URL_SAFE_NO_PAD.encode(header),
            expiration: options.expiration().to_std(),
        })
    }

    /// Signs `claims` into a fresh JWT, in compact serialization.
    pub(crate) fn sign(&self, claims: &RequestClaims<'_>) -> Result<String, SignError> {
        let now = WallClock::now_ms().as_u64() / 1000;
        let leeway = self.expiration.as_secs();
        let payload = serde_json::to_vec(&SignedRequestClaims {
            exp: now.saturating_add(leeway),
            iat: now,
            nbf: now.saturating_sub(leeway),
            claims,
        })?;

        let encoded_len = |len| base64::encoded_len(len, false).expect("length fits in usize");
        let mut token = String::with_capacity(
            self.encoded_header.len()
                + encoded_len(payload.len())
                + encoded_len(ML_DSA_44_SIGNATURE_LEN)
                + 2,
        );
        token.push_str(&self.encoded_header);
        token.push('.');
        URL_SAFE_NO_PAD.encode_string(&payload, &mut token);

        let mut signature = [0; ML_DSA_44_SIGNATURE_LEN];
        let signature_len = self.key_pair.sign(token.as_bytes(), &mut signature)?;
        token.push('.');
        URL_SAFE_NO_PAD.encode_string(&signature[..signature_len], &mut token);

        Ok(token)
    }
}

fn load_key_pair(path: &Path) -> Result<PqdsaKeyPair, KeyErrorKind> {
    let pem = pem::parse(std::fs::read(path)?)?;
    if pem.tag() != "PRIVATE KEY" {
        return Err(KeyErrorKind::UnexpectedPemTag(pem.tag().to_owned()));
    }
    Ok(PqdsaKeyPair::from_pkcs8(
        &ML_DSA_44_SIGNING,
        pem.contents(),
    )?)
}

#[derive(Debug, thiserror::Error)]
#[error("failed to load the request claims private key from '{}': {source}", path.display())]
pub struct RequestClaimsKeyError {
    path: PathBuf,
    source: KeyErrorKind,
}

#[derive(Debug, thiserror::Error)]
pub enum KeyErrorKind {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Pem(#[from] pem::PemError),
    #[error("expected a 'PRIVATE KEY' PEM block, found '{0}'")]
    UnexpectedPemTag(String),
    #[error("not a PKCS#8 ML-DSA-44 private key: {0}")]
    Key(#[from] aws_lc_rs::error::KeyRejected),
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SignError {
    #[error("failed to serialize the request claims: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("failed to sign the request claims")]
    Sign(#[from] aws_lc_rs::error::Unspecified),
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::encoding::AsDer;
    use aws_lc_rs::signature::{KeyPair, ML_DSA_44, UnparsedPublicKey};
    use googletest::prelude::*;

    use super::*;

    /// Generated with `openssl genpkey -algorithm ML-DSA-44 -provparam ml-dsa.output_formats=seed-only`
    const PRIVATE_KEY: &str = "-----BEGIN PRIVATE KEY-----
MDQCAQAwCwYJYIZIAWUDBAMRBCKAIGFUJXj3zhxY5h6OJTNrFWlnPXE2kb/xYUqY
KtljT67R
-----END PRIVATE KEY-----
";

    #[test]
    fn sign_request_claims() {
        let dir = restate_test_util::tempdir().unwrap();
        let path = dir.path().join("key.pem");
        std::fs::write(&path, PRIVATE_KEY).unwrap();

        let mut options = RequestClaimsOptions::new(path);
        options.public_key_url = Some("https://example.com/keys.json".parse().unwrap());
        let signer = RequestClaimsSigner::from_options(&options).unwrap();

        let token = signer
            .sign(&RequestClaims {
                invocation_id: "inv_1234",
                service: "Greeter",
                handler: "greet",
                key: Some("charles"),
            })
            .unwrap();

        let (signed, signature) = token.rsplit_once('.').unwrap();
        let (header, payload) = signed.split_once('.').unwrap();
        let decode = |part: &str| -> serde_json::Value {
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
        };

        assert_that!(
            decode(header),
            eq(serde_json::json!({
                "alg": "ML-DSA-44",
                "typ": "JWT",
                "jku": "https://example.com/keys.json",
            }))
        );

        let mut claims = decode(payload);
        let iat = claims["iat"].as_u64().unwrap();
        claims.as_object_mut().unwrap().remove("iat");
        assert_that!(
            claims,
            eq(serde_json::json!({
                "invocation_id": "inv_1234",
                "service": "Greeter",
                "handler": "greet",
                "key": "charles",
                "nbf": iat - 60,
                "exp": iat + 60,
            }))
        );

        let public_key = signer.key_pair.public_key().as_der().unwrap();
        assert_that!(
            UnparsedPublicKey::new(&ML_DSA_44, public_key.as_ref()).verify(
                signed.as_bytes(),
                &URL_SAFE_NO_PAD.decode(signature).unwrap()
            ),
            ok(anything())
        );
    }
}
