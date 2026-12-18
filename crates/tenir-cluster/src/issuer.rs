// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! The issuer of the cluster's service account tokens, as the API server
//! names it in its discovery document, `/.well-known/openid-configuration`.
//!
//! Kubernetes names `https://kubernetes.default.svc.cluster.local` unless the
//! API server is started with another `--service-account-issuer`, which a
//! managed cluster's API server often is. Every service account may read the
//! document, through Kubernetes' own binding for issuer discovery
//! (`system:service-account-issuer-discovery`), so the keeper reads it with
//! its own account.
//!
//! What the document says is taken only as an `https` URL of at most
//! [`ISSUER_AT_MOST`] characters, of the characters a URL of an issuer
//! needs: it goes into a parameter of the record, the door's files, the key
//! relay's arguments and the words of a pull request. Anything else is a
//! read that failed, with why.

use std::time::Duration;

use http::{Request, StatusCode, header};
use http_body_util::{BodyExt, LengthLimitError, Limited};

use crate::Reader;

/// Where the API server serves its discovery document.
pub const DISCOVERY_PATH: &str = "/.well-known/openid-configuration";
/// How long the read may take, from the request to the last byte.
pub const ISSUER_WITHIN: Duration = Duration::from_secs(5);
/// The most of the discovery document read: it is a few hundred bytes.
pub const DISCOVERY_AT_MOST: usize = 64 * 1024;
/// The longest issuer taken.
pub const ISSUER_AT_MOST: usize = 512;

impl Reader {
    /// The issuer the API server's discovery document names, or why it could
    /// not be read, within [`ISSUER_WITHIN`].
    pub async fn service_account_issuer(&self) -> Result<String, String> {
        self.service_account_issuer_within(ISSUER_WITHIN).await
    }

    /// As [`Reader::service_account_issuer`], within `within`. No redirect is
    /// followed: any answer but 200 is one that failed.
    pub async fn service_account_issuer_within(&self, within: Duration) -> Result<String, String> {
        let ask = async {
            let request = Request::get(DISCOVERY_PATH)
                .header(header::ACCEPT, "application/json")
                .body(kube::client::Body::empty())
                .map_err(|e| format!("the request for {DISCOVERY_PATH}: {e}"))?;
            let answer = self
                .client
                .send(request)
                .await
                .map_err(|e| format!("asking the API server for {DISCOVERY_PATH}: {e}"))?;
            let status = answer.status();
            if status != StatusCode::OK {
                return Err(format!(
                    "the API server answered {} for {DISCOVERY_PATH}",
                    status.as_u16()
                ));
            }
            let body = Limited::new(answer.into_body(), DISCOVERY_AT_MOST)
                .collect()
                .await
                .map_err(|e| {
                    if e.is::<LengthLimitError>() {
                        format!(
                            "the API server's {DISCOVERY_PATH} is over {DISCOVERY_AT_MOST} bytes"
                        )
                    } else {
                        format!("reading the API server's {DISCOVERY_PATH}: {e}")
                    }
                })?
                .to_bytes();
            issuer_of(&body)
        };
        tokio::time::timeout(within, ask).await.unwrap_or_else(|_| {
            Err(format!(
                "the API server did not answer {DISCOVERY_PATH} within {}s",
                within.as_secs()
            ))
        })
    }
}

/// The issuer a discovery document names, once it is taken as sane.
pub fn issuer_of(document: &[u8]) -> Result<String, String> {
    let document: serde_json::Value = serde_json::from_slice(document)
        .map_err(|e| format!("the API server's {DISCOVERY_PATH} is not JSON: {e}"))?;
    let issuer = document
        .get("issuer")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("the API server's {DISCOVERY_PATH} names no issuer"))?;
    sane(issuer)
        .map_err(|why| format!("the API server's {DISCOVERY_PATH} names an issuer {why}"))?;
    Ok(issuer.to_owned())
}

/// Whether `issuer` is an `https` URL with a host, of at most
/// [`ISSUER_AT_MOST`] characters, of letters, digits and `-._~:/%` alone:
/// why not, without the issuer itself, which is not to be repeated.
pub fn sane(issuer: &str) -> Result<(), String> {
    if issuer.len() > ISSUER_AT_MOST {
        return Err(format!("longer than {ISSUER_AT_MOST} characters"));
    }
    let Some(rest) = issuer.strip_prefix("https://") else {
        return Err("that is not an https URL".to_owned());
    };
    if rest.split('/').next().is_none_or(str::is_empty) {
        return Err("with no host".to_owned());
    }
    if !issuer
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-._~:/%".contains(c))
    {
        return Err("with a character other than letters, digits and -._~:/%".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_https_issuer_of_a_sane_length_is_taken() {
        for issuer in [
            "https://kubernetes.default.svc.cluster.local",
            "https://container.googleapis.com/v1/projects/p/locations/europe-west1-b/clusters/c",
            "https://oidc.example.com/id/0123ABCD",
            "https://issuer.example.com:8443/tenant/",
        ] {
            assert_eq!(sane(issuer), Ok(()), "{issuer}");
        }
    }

    #[test]
    fn anything_else_is_refused_with_why() {
        for (issuer, why) in [
            ("http://kubernetes.default.svc", "not an https URL"),
            ("kubernetes.default.svc", "not an https URL"),
            ("https://", "no host"),
            ("https:///path", "no host"),
            ("https://a.example/ b", "a character other than"),
            ("https://a.example/\nb", "a character other than"),
            ("https://a.example/`b`", "a character other than"),
            ("https://a.example/?q=1", "a character other than"),
            ("https://a.example/@someone", "a character other than"),
        ] {
            let found = sane(issuer).expect_err(issuer);
            assert!(found.contains(why), "{issuer}: {found}");
        }
        let long = format!("https://a.example/{}", "a".repeat(ISSUER_AT_MOST));
        assert!(
            sane(&long)
                .expect_err("too long")
                .contains("longer than 512")
        );
        assert!(sane(&long[..ISSUER_AT_MOST]).is_ok());
    }

    #[test]
    fn the_document_must_be_json_and_name_its_issuer() {
        assert_eq!(
            issuer_of(br#"{"issuer":"https://a.example","jwks_uri":"https://a.example/keys"}"#),
            Ok("https://a.example".to_owned())
        );
        assert!(
            issuer_of(b"<html>")
                .expect_err("no JSON")
                .contains("not JSON")
        );
        assert!(
            issuer_of(b"{}")
                .expect_err("no issuer")
                .contains("names no issuer")
        );
        assert!(
            issuer_of(br#"{"issuer":42}"#)
                .expect_err("not text")
                .contains("names no issuer")
        );
        let refused = issuer_of(br#"{"issuer":"http://a.example"}"#).expect_err("http");
        assert!(refused.contains("not an https URL"), "{refused}");
        assert!(!refused.contains("a.example"), "{refused}");
    }
}
