use std::io;

use crate::ns;
use crate::sasl::SaslError;
use crate::xml::{Element, ParseError};

/// Conditions defined in RFC 6120 section 4.9.3.
pub const STREAM_CONDITIONS: &[&str] = &[
    "bad-format",
    "bad-namespace-prefix",
    "conflict",
    "connection-timeout",
    "host-gone",
    "host-unknown",
    "improper-addressing",
    "internal-server-error",
    "invalid-from",
    "invalid-namespace",
    "invalid-xml",
    "not-authorized",
    "not-well-formed",
    "policy-violation",
    "remote-connection-failed",
    "reset",
    "resource-constraint",
    "restricted-xml",
    "see-other-host",
    "system-shutdown",
    "undefined-condition",
    "unsupported-encoding",
    "unsupported-feature",
    "unsupported-stanza-type",
    "unsupported-version",
];

/// Conditions defined in RFC 6120 section 8.3.3.
pub const STANZA_CONDITIONS: &[&str] = &[
    "bad-request",
    "conflict",
    "feature-not-implemented",
    "forbidden",
    "gone",
    "internal-server-error",
    "item-not-found",
    "jid-malformed",
    "not-acceptable",
    "not-allowed",
    "not-authorized",
    "policy-violation",
    "recipient-unavailable",
    "redirect",
    "registration-required",
    "remote-server-not-found",
    "remote-server-timeout",
    "resource-constraint",
    "service-unavailable",
    "subscription-required",
    "undefined-condition",
    "unexpected-request",
];

/// Conditions defined in RFC 6120 section 6.5.
pub const SASL_CONDITIONS: &[&str] = &[
    "aborted",
    "account-disabled",
    "credentials-expired",
    "encryption-required",
    "incorrect-encoding",
    "invalid-authzid",
    "invalid-mechanism",
    "malformed-request",
    "mechanism-too-weak",
    "not-authorized",
    "temporary-auth-failure",
];

/// A `<stream:error/>` received from the server, already checked against the
/// syntax rules of RFC 6120 section 4.9.2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamError {
    pub condition: String,
    pub text: Option<String>,
    pub element: Element,
}

impl StreamError {
    pub fn parse(el: &Element) -> Result<Self, Error> {
        if !el.is("error", ns::STREAM) {
            return Err(Error::Protocol(format!("not a stream error: {el}")));
        }
        let conditions: Vec<&Element> = el.elements().filter(|c| c.ns() == ns::STREAM_ERRORS && c.name() != "text").collect();
        let [condition] = conditions.as_slice() else {
            return Err(Error::Protocol(format!("stream error must carry exactly one defined condition (RFC 6120 4.9.2): {el}")));
        };
        if !STREAM_CONDITIONS.contains(&condition.name()) {
            return Err(Error::Protocol(format!("undefined stream error condition <{}/>: {el}", condition.name())));
        }
        let texts: Vec<_> = el.find_all("text", ns::STREAM_ERRORS).collect();
        if texts.len() > 1 {
            return Err(Error::Protocol(format!("stream error has more than one <text/>: {el}")));
        }
        Ok(Self { condition: condition.name().to_owned(), text: texts.first().map(|t| t.text_content()), element: el.clone() })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("timed out waiting for {0}")]
    Timeout(String),
    #[error("server closed the TCP connection")]
    ConnectionClosed,
    #[error("server closed its stream")]
    StreamClosed,
    #[error("server sent stream error <{}/>{}", .0.condition, .0.text.as_deref().map(|t| format!(": {t}")).unwrap_or_default())]
    Stream(Box<StreamError>),
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error("TLS: {0}")]
    Tls(String),
    #[error("SASL failure <{condition}/>{}", .text.as_deref().map(|t| format!(": {t}")).unwrap_or_default())]
    SaslFailure { condition: String, text: Option<String>, element: Box<Element> },
    #[error(transparent)]
    Sasl(#[from] SaslError),
    #[error("protocol violation: {0}")]
    Protocol(String),
}

impl Error {
    pub fn stream_condition(&self) -> Option<&str> {
        match self {
            Error::Stream(e) => Some(&e.condition),
            _ => None,
        }
    }
}
