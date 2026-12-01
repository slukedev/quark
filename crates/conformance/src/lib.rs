//! A black-box conformance suite for XMPP servers.
//!
//! The suite talks to a running server over the wire, exactly as a client
//! would, and checks the server against RFC 6120 (core), RFC 6121 (IM and
//! presence), RFC 7590 (TLS), RFC 7622 (addresses) and the XEPs named in the
//! XEP-0479 compliance suites. The library holds the client machinery; the
//! tests live in `tests/`.

pub mod accounts;
pub mod config;
pub mod disco;
pub mod error;
pub mod harness;
pub mod im;
pub mod jid;
pub mod negotiate;
pub mod ns;
pub mod sasl;
pub mod session;
pub mod stanza;
pub mod stream;
pub mod tls;
pub mod xml;

pub use config::{Config, area};
pub use error::Error;
pub use harness::{Ctx, Target};
pub use jid::Jid;
pub use session::{LoginOptions, Session};
pub use stream::XmppStream;
pub use xml::Element;

/// A random lowercase alphanumeric string, used for ids and account names.
pub fn random_token(len: usize) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut bytes = vec![0u8; len];
    rand::fill(&mut bytes[..]);
    bytes.iter().map(|b| ALPHABET[usize::from(*b) % ALPHABET.len()] as char).collect()
}
