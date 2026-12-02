//! Signed, expiring grants: which document a page may open.
//!
//! The server that renders a page decides who may edit which document and
//! hands the browser a grant. The channel trusts the grant rather than
//! anything the client names. This is yrby-rails' signed GlobalID
//! (`record.collaborative_sgid(name)`), as a standard JWT (HS256):
//!
//! ```json
//! { "aud": "yrby", "sub": "Post/0192f7b4-…", "name": "body", "exp": 1790000000 }
//! ```
//!
//! - `sub` says which document: an opaque key, or a reference to a record
//!   that the verifier looks up (loco-yrby grants carry `<RecordType>/<pid>`).
//! - `name` is the attribute. A grant for one attribute of a record does not
//!   open another, as the sgid's purpose (`yrby/<name>`) ensures in Rails.
//! - `aud` is always `yrby`, so a grant is never mistaken for another kind of
//!   token: a verifier that expects no audience, or a different one, rejects it.
//!
//! Sign with a secret of its own, not the one that signs logins.
//!
//! As a [`DocumentAuthorizer`](crate::engine::DocumentAuthorizer), a
//! [`GrantSigner`] opens the document whose key is the grant's `sub`. So with
//! it, `sub` has to be the whole key, attribute included (`Post/1/body`):
//! grants for `body` and `title` that both say `Post/1` would open the same
//! document. A `sub` that names a record needs an authorizer of your own that
//! turns record and attribute into a key.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// The audience every grant carries.
pub const AUDIENCE: &str = "yrby";

// The only header a grant is signed with or accepted under.
const HEADER: &str = r#"{"alg":"HS256","typ":"JWT"}"#;

#[derive(Deserialize)]
struct Header {
    alg: String,
}

#[derive(Serialize)]
struct Claims<'a> {
    aud: &'a str,
    sub: &'a str,
    name: &'a str,
    exp: i64,
}

// What a grant has to carry to be accepted. `nbf` is honoured if another
// issuer sets it; `sign` never does.
#[derive(Deserialize)]
struct Presented {
    aud: Audience,
    sub: String,
    name: String,
    exp: i64,
    nbf: Option<i64>,
}

// A JWT's audience is one string or a list of them.
#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Audience {
    fn includes(&self, audience: &str) -> bool {
        match self {
            Audience::One(one) => one == audience,
            Audience::Many(many) => many.iter().any(|one| one == audience),
        }
    }
}

/// Signs and verifies grants with one secret.
#[derive(Clone)]
pub struct GrantSigner {
    secret: Vec<u8>,
}

// The secret stays out of logs.
impl std::fmt::Debug for GrantSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrantSigner").finish_non_exhaustive()
    }
}

impl GrantSigner {
    pub fn new(secret: impl AsRef<[u8]>) -> Self {
        Self {
            secret: secret.as_ref().to_vec(),
        }
    }

    /// A grant to the document `subject` as attribute `name`, valid for
    /// `ttl_seconds` (zero or negative gives an already-expired grant, for
    /// tests).
    pub fn sign(&self, subject: &str, name: &str, ttl_seconds: i64) -> String {
        let claims = Claims {
            aud: AUDIENCE,
            sub: subject,
            name,
            exp: now().saturating_add(ttl_seconds),
        };
        let claims = serde_json::to_vec(&claims).expect("a grant's claims are plain strings");
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(HEADER),
            URL_SAFE_NO_PAD.encode(claims)
        );
        let signature = self.mac(&signed).finalize().into_bytes();
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
    }

    /// The subject, if `grant` is authentic, unexpired, a yrby grant, and for `name`.
    pub fn verify(&self, grant: &str, name: &str) -> Option<String> {
        // header.claims.signature, and nothing else.
        let (signed, signature) = grant.rsplit_once('.')?;
        let (header, claims) = signed.split_once('.')?;
        if claims.contains('.') {
            return None;
        }
        // Only HS256. A token that names another algorithm, or none, is
        // refused before its signature is looked at.
        let header: Header = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).ok()?).ok()?;
        if header.alg != "HS256" {
            return None;
        }
        // Compared in constant time.
        let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
        self.mac(signed).verify_slice(&signature).ok()?;

        let claims: Presented =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).ok()?).ok()?;
        let now = now();
        let current = claims.exp > now && claims.nbf.is_none_or(|nbf| nbf <= now);
        (current && claims.aud.includes(AUDIENCE) && claims.name == name).then_some(claims.sub)
    }

    fn mac(&self, signed: &str) -> Hmac<Sha256> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC accepts keys of any length");
        mac.update(signed.as_bytes());
        mac
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A token with any claims and any header, signed the standard way.
    fn token_with(header: &str, claims: serde_json::Value, secret: &str) -> String {
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(signed.as_bytes());
        format!(
            "{signed}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        )
    }

    fn token(claims: serde_json::Value, secret: &str) -> String {
        token_with(HEADER, claims, secret)
    }

    // The signature is standard HS256: this is the example token from
    // jwt.io, which any JWT library produces for this header, payload and
    // secret. If the signing here drifted from the standard, another
    // library could no longer check or issue a grant.
    #[test]
    fn signs_as_any_hs256_jwt_library_does() {
        let signed = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ";
        let signature = GrantSigner::new("your-256-bit-secret")
            .mac(signed)
            .finalize()
            .into_bytes();
        assert_eq!(
            URL_SAFE_NO_PAD.encode(signature),
            "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
        );
        // And a grant is that shape: the HS256 header, then the claims.
        let grant = GrantSigner::new("s3cret").sign("Post/abc", "body", 60);
        let parts: Vec<&str> = grant.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9");
        let claims: serde_json::Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "yrby");
        assert_eq!(claims["sub"], "Post/abc");
        assert_eq!(claims["name"], "body");
        assert!(claims["exp"].as_i64().unwrap() > now());
    }

    #[test]
    fn round_trips_a_grant() {
        let signer = GrantSigner::new("s3cret");
        let grant = signer.sign("Post/abc", "body", 60);
        assert_eq!(signer.verify(&grant, "body").as_deref(), Some("Post/abc"));
    }

    #[test]
    fn refuses_other_names_expired_grants_and_other_secrets() {
        let signer = GrantSigner::new("s3cret");
        let grant = signer.sign("Post/abc", "body", 60);
        assert_eq!(signer.verify(&grant, "title"), None);
        assert_eq!(
            signer.verify(&signer.sign("Post/abc", "body", -1), "body"),
            None
        );
        assert_eq!(GrantSigner::new("other").verify(&grant, "body"), None);
        // A grant that lasts no time at all has already expired.
        assert_eq!(
            signer.verify(&signer.sign("Post/abc", "body", 0), "body"),
            None
        );
    }

    #[test]
    fn refuses_other_algorithms_and_grants_not_yet_valid() {
        let signer = GrantSigner::new("s3cret");
        let exp = now() + 60;
        let claims =
            serde_json::json!({ "aud": "yrby", "sub": "Post/abc", "name": "body", "exp": exp });
        // The same claims and a correct HS256 signature verify...
        assert_eq!(
            signer
                .verify(&token(claims.clone(), "s3cret"), "body")
                .as_deref(),
            Some("Post/abc")
        );
        // ...but not under a header that names any other algorithm.
        for alg in ["HS384", "HS512", "RS256", "none"] {
            let header = format!(r#"{{"alg":"{alg}","typ":"JWT"}}"#);
            assert_eq!(
                signer.verify(&token_with(&header, claims.clone(), "s3cret"), "body"),
                None,
                "{alg}"
            );
        }
        // A list of audiences is fine if yrby is in it.
        let listed = serde_json::json!({ "aud": ["api", "yrby"], "sub": "Post/abc", "name": "body", "exp": exp });
        assert_eq!(
            signer.verify(&token(listed, "s3cret"), "body").as_deref(),
            Some("Post/abc")
        );
        // Another issuer's "not before" is honoured.
        let early = serde_json::json!({ "aud": "yrby", "sub": "Post/abc", "name": "body", "exp": exp + 7200, "nbf": now() + 3600 });
        assert_eq!(signer.verify(&token(early, "s3cret"), "body"), None);
    }

    #[test]
    fn refuses_tokens_that_are_not_yrby_grants() {
        let signer = GrantSigner::new("s3cret");
        let exp = now() + 60;
        // Right secret and shape, wrong or missing audience: say, a login token.
        let login = token(
            serde_json::json!({ "sub": "Post/abc", "name": "body", "exp": exp }),
            "s3cret",
        );
        let other = token(
            serde_json::json!({ "aud": "api", "sub": "Post/abc", "name": "body", "exp": exp }),
            "s3cret",
        );
        let forever = token(
            serde_json::json!({ "aud": "yrby", "sub": "Post/abc", "name": "body" }),
            "s3cret",
        );
        assert_eq!(signer.verify(&login, "body"), None);
        assert_eq!(signer.verify(&other, "body"), None);
        assert_eq!(signer.verify(&forever, "body"), None, "a grant must expire");
    }

    #[test]
    fn refuses_tampered_and_malformed_grants() {
        let signer = GrantSigner::new("s3cret");
        let grant = signer.sign("Post/abc", "body", 60);
        let (head, signature) = grant.rsplit_once('.').unwrap();
        let forged = token(
            serde_json::json!({ "aud": "yrby", "sub": "Post/other", "name": "body", "exp": now() + 60 }),
            "guess",
        );
        let (forged_head, _) = forged.rsplit_once('.').unwrap();
        assert_eq!(
            signer.verify(&format!("{forged_head}.{signature}"), "body"),
            None
        );
        assert_eq!(signer.verify(head, "body"), None);
        assert_eq!(signer.verify("", "body"), None);
        assert_eq!(signer.verify("forged--00", "body"), None);
    }

    #[test]
    fn refuses_an_unsigned_token() {
        // alg "none": the classic JWT downgrade.
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none","typ":"JWT"}"#);
        let claims = URL_SAFE_NO_PAD.encode(format!(
            r#"{{"aud":"yrby","sub":"Post/abc","name":"body","exp":{}}}"#,
            now() + 60
        ));
        assert_eq!(
            GrantSigner::new("s3cret").verify(&format!("{header}.{claims}."), "body"),
            None
        );
    }
}
