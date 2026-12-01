//! Client side of the SASL mechanisms XMPP servers are expected to offer:
//! PLAIN (RFC 4616) and SCRAM (RFC 5802, RFC 7677), with optional
//! `tls-exporter` channel binding (RFC 9266) for the `-PLUS` variants.

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hash {
    Sha1,
    Sha256,
}

impl Hash {
    fn hmac(self, key: &[u8], data: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha1 => {
                let mut m = <Hmac<Sha1> as Mac>::new_from_slice(key).expect("hmac accepts any key length");
                m.update(data);
                m.finalize().into_bytes().to_vec()
            }
            Hash::Sha256 => {
                let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("hmac accepts any key length");
                m.update(data);
                m.finalize().into_bytes().to_vec()
            }
        }
    }

    fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Hash::Sha1 => Sha1::digest(data).to_vec(),
            Hash::Sha256 => Sha256::digest(data).to_vec(),
        }
    }

    fn hi(self, password: &[u8], salt: &[u8], iterations: u32) -> Vec<u8> {
        match self {
            Hash::Sha1 => {
                let mut out = [0u8; 20];
                pbkdf2::pbkdf2_hmac::<Sha1>(password, salt, iterations, &mut out);
                out.to_vec()
            }
            Hash::Sha256 => {
                let mut out = [0u8; 32];
                pbkdf2::pbkdf2_hmac::<Sha256>(password, salt, iterations, &mut out);
                out.to_vec()
            }
        }
    }
}

/// A SASL mechanism this client implements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mechanism {
    Plain,
    ScramSha1,
    ScramSha256,
    ScramSha1Plus,
    ScramSha256Plus,
}

impl Mechanism {
    pub fn name(self) -> &'static str {
        match self {
            Mechanism::Plain => "PLAIN",
            Mechanism::ScramSha1 => "SCRAM-SHA-1",
            Mechanism::ScramSha256 => "SCRAM-SHA-256",
            Mechanism::ScramSha1Plus => "SCRAM-SHA-1-PLUS",
            Mechanism::ScramSha256Plus => "SCRAM-SHA-256-PLUS",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "PLAIN" => Mechanism::Plain,
            "SCRAM-SHA-1" => Mechanism::ScramSha1,
            "SCRAM-SHA-256" => Mechanism::ScramSha256,
            "SCRAM-SHA-1-PLUS" => Mechanism::ScramSha1Plus,
            "SCRAM-SHA-256-PLUS" => Mechanism::ScramSha256Plus,
            _ => return None,
        })
    }

    pub fn is_plus(self) -> bool {
        matches!(self, Mechanism::ScramSha1Plus | Mechanism::ScramSha256Plus)
    }

    /// Strongest first, so callers can pick the best mutually supported one.
    pub const PREFERENCE: [Mechanism; 5] =
        [Mechanism::ScramSha256Plus, Mechanism::ScramSha1Plus, Mechanism::ScramSha256, Mechanism::ScramSha1, Mechanism::Plain];
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SaslError {
    #[error("credentials are not valid SASLprep input: {0}")]
    Prep(String),
    #[error("server message is malformed: {0}")]
    Malformed(String),
    #[error("server nonce does not extend the client nonce")]
    NonceMismatch,
    #[error("iteration count {0} is not usable")]
    BadIterations(u32),
    #[error("server reported error: {0}")]
    ServerError(String),
    #[error("server signature did not verify; the server does not know the password")]
    BadServerSignature,
}

pub fn b64(data: &[u8]) -> String {
    BASE64_STANDARD.encode(data)
}

pub fn unb64(data: &str) -> Result<Vec<u8>, SaslError> {
    BASE64_STANDARD.decode(data.trim()).map_err(|e| SaslError::Malformed(format!("bad base64: {e}")))
}

pub fn saslprep(s: &str) -> Result<String, SaslError> {
    stringprep::saslprep(s).map(|c| c.into_owned()).map_err(|e| SaslError::Prep(e.to_string()))
}

/// PLAIN initial response: `authzid NUL authcid NUL password`.
pub fn plain_initial_response(authzid: &str, username: &str, password: &str) -> Result<Vec<u8>, SaslError> {
    let user = saslprep(username)?;
    let pass = saslprep(password)?;
    let mut out = Vec::new();
    out.extend_from_slice(authzid.as_bytes());
    out.push(0);
    out.extend_from_slice(user.as_bytes());
    out.push(0);
    out.extend_from_slice(pass.as_bytes());
    Ok(out)
}

/// How the client advertises channel binding in the GS2 header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelBinding {
    /// `n`: the client does not support channel binding.
    None,
    /// `y`: the client supports it but believes the server does not. A server
    /// that does support it MUST fail the exchange (RFC 5802 section 6).
    ClientSupportsOnly,
    /// `p=<type>` with the binding data.
    Bound { kind: String, data: Vec<u8> },
}

fn scram_escape(s: &str) -> String {
    s.replace('=', "=3D").replace(',', "=2C")
}

fn parse_attrs(msg: &str) -> Result<Vec<(char, &str)>, SaslError> {
    msg.split(',')
        .map(|part| {
            let mut chars = part.chars();
            let k = chars.next().ok_or_else(|| SaslError::Malformed(msg.to_owned()))?;
            let rest = &part[k.len_utf8()..];
            let v = rest.strip_prefix('=').ok_or_else(|| SaslError::Malformed(format!("attribute without value in {msg:?}")))?;
            Ok((k, v))
        })
        .collect()
}

/// Client state for one SCRAM exchange.
#[derive(Debug)]
pub struct Scram {
    hash: Hash,
    username: String,
    password: String,
    authzid: Option<String>,
    cnonce: String,
    binding: ChannelBinding,
    client_first_bare: String,
    expected_server_signature: Option<Vec<u8>>,
    pub server_iterations: Option<u32>,
    pub server_salt: Option<Vec<u8>>,
}

impl Scram {
    pub fn new(hash: Hash, username: &str, password: &str, binding: ChannelBinding) -> Result<Self, SaslError> {
        let mut raw = [0u8; 24];
        rand::fill(&mut raw);
        Self::with_nonce(hash, username, password, binding, &b64(&raw))
    }

    pub fn with_nonce(hash: Hash, username: &str, password: &str, binding: ChannelBinding, cnonce: &str) -> Result<Self, SaslError> {
        Ok(Self {
            hash,
            username: saslprep(username)?,
            password: saslprep(password)?,
            authzid: None,
            cnonce: cnonce.to_owned(),
            binding,
            client_first_bare: String::new(),
            expected_server_signature: None,
            server_iterations: None,
            server_salt: None,
        })
    }

    #[must_use]
    pub fn with_authzid(mut self, authzid: &str) -> Self {
        self.authzid = Some(authzid.to_owned());
        self
    }

    fn gs2_header(&self) -> String {
        let flag = match &self.binding {
            ChannelBinding::None => "n".to_owned(),
            ChannelBinding::ClientSupportsOnly => "y".to_owned(),
            ChannelBinding::Bound { kind, .. } => format!("p={kind}"),
        };
        let authz = self.authzid.as_deref().map(|a| format!("a={}", scram_escape(a))).unwrap_or_default();
        format!("{flag},{authz},")
    }

    pub fn client_first(&mut self) -> String {
        self.client_first_bare = format!("n={},r={}", scram_escape(&self.username), self.cnonce);
        format!("{}{}", self.gs2_header(), self.client_first_bare)
    }

    /// Consumes `server-first-message` and returns `client-final-message`.
    pub fn client_final(&mut self, server_first: &str) -> Result<String, SaslError> {
        self.client_final_with_proof(server_first, false)
    }

    /// Like [`Scram::client_final`], optionally corrupting the proof so tests
    /// can check that the server rejects it.
    pub fn client_final_with_proof(&mut self, server_first: &str, corrupt: bool) -> Result<String, SaslError> {
        let attrs = parse_attrs(server_first)?;
        if let Some((_, e)) = attrs.iter().find(|(k, _)| *k == 'e') {
            return Err(SaslError::ServerError((*e).to_owned()));
        }
        if attrs.first().map(|(k, _)| *k) == Some('m') {
            return Err(SaslError::Malformed("server sent mandatory extension".into()));
        }
        let get = |key: char| {
            attrs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| *v)
                .ok_or_else(|| SaslError::Malformed(format!("missing '{key}' in {server_first:?}")))
        };
        let nonce = get('r')?;
        if !nonce.starts_with(&self.cnonce) || nonce.len() <= self.cnonce.len() {
            return Err(SaslError::NonceMismatch);
        }
        let salt = unb64(get('s')?)?;
        if salt.is_empty() {
            return Err(SaslError::Malformed("empty salt".into()));
        }
        let iterations: u32 = get('i')?.parse().map_err(|_| SaslError::Malformed(format!("bad iteration count in {server_first:?}")))?;
        if iterations == 0 {
            return Err(SaslError::BadIterations(iterations));
        }
        self.server_iterations = Some(iterations);
        self.server_salt = Some(salt.clone());

        let mut cbind_input = self.gs2_header().into_bytes();
        if let ChannelBinding::Bound { data, .. } = &self.binding {
            cbind_input.extend_from_slice(data);
        }
        let without_proof = format!("c={},r={nonce}", b64(&cbind_input));
        let auth_message = format!("{},{server_first},{without_proof}", self.client_first_bare);

        let h = self.hash;
        let salted = h.hi(self.password.as_bytes(), &salt, iterations);
        let client_key = h.hmac(&salted, b"Client Key");
        let stored_key = h.digest(&client_key);
        let client_signature = h.hmac(&stored_key, auth_message.as_bytes());
        let mut proof: Vec<u8> = client_key.iter().zip(&client_signature).map(|(a, b)| a ^ b).collect();
        if corrupt {
            proof[0] ^= 0xff;
        }
        let server_key = h.hmac(&salted, b"Server Key");
        self.expected_server_signature = Some(h.hmac(&server_key, auth_message.as_bytes()));
        Ok(format!("{without_proof},p={}", b64(&proof)))
    }

    /// Verifies `server-final-message`. A server that cannot produce the
    /// right signature does not actually hold the credentials.
    pub fn verify_server_final(&self, server_final: &str) -> Result<(), SaslError> {
        let attrs = parse_attrs(server_final)?;
        if let Some((_, e)) = attrs.iter().find(|(k, _)| *k == 'e') {
            return Err(SaslError::ServerError((*e).to_owned()));
        }
        let v = attrs
            .iter()
            .find(|(k, _)| *k == 'v')
            .map(|(_, v)| *v)
            .ok_or_else(|| SaslError::Malformed(format!("missing verifier in {server_final:?}")))?;
        let got = unb64(v)?;
        match &self.expected_server_signature {
            Some(expected) if *expected == got => Ok(()),
            _ => Err(SaslError::BadServerSignature),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scram_sha1_matches_rfc5802_example() {
        let mut s = Scram::with_nonce(Hash::Sha1, "user", "pencil", ChannelBinding::None, "fyko+d2lbbFgONRv9qkxdawL").unwrap();
        assert_eq!(s.client_first(), "n,,n=user,r=fyko+d2lbbFgONRv9qkxdawL");
        let fin = s.client_final("r=fyko+d2lbbFgONRv9qkxdawL3rfcNHYJY1ZVvWVs7j,s=QSXCR+Q6sek8bf92,i=4096").unwrap();
        assert_eq!(fin, "c=biws,r=fyko+d2lbbFgONRv9qkxdawL3rfcNHYJY1ZVvWVs7j,p=v0X8v3Bz2T0CJGbJQyF0X+HI4Ts=");
        s.verify_server_final("v=rmF9pqV8S7suAoZWja4dJRkFsKQ=").unwrap();
    }

    #[test]
    fn scram_sha256_matches_rfc7677_example() {
        let mut s = Scram::with_nonce(Hash::Sha256, "user", "pencil", ChannelBinding::None, "rOprNGfwEbeRWgbNEkqO").unwrap();
        assert_eq!(s.client_first(), "n,,n=user,r=rOprNGfwEbeRWgbNEkqO");
        let fin = s.client_final("r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096").unwrap();
        assert_eq!(fin, "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=");
        s.verify_server_final("v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=").unwrap();
    }

    #[test]
    fn forged_server_signature_is_rejected() {
        let mut s = Scram::with_nonce(Hash::Sha1, "user", "pencil", ChannelBinding::None, "fyko+d2lbbFgONRv9qkxdawL").unwrap();
        s.client_first();
        s.client_final("r=fyko+d2lbbFgONRv9qkxdawL3rfcNHYJY1ZVvWVs7j,s=QSXCR+Q6sek8bf92,i=4096").unwrap();
        assert_eq!(s.verify_server_final("v=AAAAAAAAAAAAAAAAAAAAAAAAAAA="), Err(SaslError::BadServerSignature));
    }

    #[test]
    fn server_first_validation() {
        let cases = [
            ("r=other3rfcNHYJY,s=QSXCR+Q6sek8bf92,i=4096", SaslError::NonceMismatch),
            ("r=abc,s=QSXCR+Q6sek8bf92,i=4096", SaslError::NonceMismatch),
            ("r=abcdef,s=QSXCR+Q6sek8bf92,i=0", SaslError::BadIterations(0)),
            ("e=other-error", SaslError::ServerError("other-error".into())),
        ];
        for (msg, want) in cases {
            let mut s = Scram::with_nonce(Hash::Sha1, "u", "p", ChannelBinding::None, "abc").unwrap();
            s.client_first();
            assert_eq!(s.client_final(msg).unwrap_err(), want, "{msg}");
        }
        let mut s = Scram::with_nonce(Hash::Sha1, "u", "p", ChannelBinding::None, "abc").unwrap();
        s.client_first();
        assert!(matches!(s.client_final("r=abcdef,i=4096"), Err(SaslError::Malformed(_))));
    }

    #[test]
    fn gs2_header_reflects_binding_and_escapes_names() {
        let mut s =
            Scram::with_nonce(Hash::Sha256, "a,b=c", "p", ChannelBinding::Bound { kind: "tls-exporter".into(), data: vec![1, 2, 3] }, "n")
                .unwrap()
                .with_authzid("x@y");
        assert_eq!(s.client_first(), "p=tls-exporter,a=x@y,n=a=2Cb=3Dc,r=n");
        let fin = s.client_final("r=nX,s=AAAA,i=1").unwrap();
        let c = fin.strip_prefix("c=").unwrap().split(',').next().unwrap();
        assert_eq!(unb64(c).unwrap(), b"p=tls-exporter,a=x@y,\x01\x02\x03");

        let mut y = Scram::with_nonce(Hash::Sha1, "u", "p", ChannelBinding::ClientSupportsOnly, "n").unwrap();
        assert!(y.client_first().starts_with("y,,"));
    }

    #[test]
    fn plain_message_layout_and_saslprep() {
        assert_eq!(plain_initial_response("", "user", "pass\u{00A0}word").unwrap(), b"\0user\0pass word");
        assert!(plain_initial_response("", "user", "bad\u{0007}").is_err());
    }
}
