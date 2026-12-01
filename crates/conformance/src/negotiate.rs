//! Stream negotiation steps after the transport: SASL (RFC 6120 section 6)
//! and resource binding (section 7).

use std::sync::Arc;

use crate::config::Config;
use crate::error::{Error, SASL_CONDITIONS};
use crate::ns;
use crate::sasl::{self, ChannelBinding, Hash, Mechanism, Scram};
use crate::stream::XmppStream;
use crate::xml::Element;

/// Opens a stream and completes STARTTLS. Features of the secured stream are
/// in `stream.features`.
pub async fn connect_secured(cfg: Arc<Config>) -> Result<XmppStream, Error> {
    let mut s = XmppStream::connect(cfg).await?;
    s.open().await?;
    s.starttls().await?;
    Ok(s)
}

/// What to put in the SASL exchange, for tests that probe failure paths.
#[derive(Clone, Debug)]
pub struct SaslRequest<'a> {
    pub mechanism: Mechanism,
    pub username: &'a str,
    pub password: &'a str,
    pub authzid: Option<&'a str>,
    /// For SCRAM-PLUS: send `y` instead of binding, to check downgrade protection.
    pub claim_no_server_binding: bool,
    pub corrupt_proof: bool,
}

impl<'a> SaslRequest<'a> {
    pub fn new(mechanism: Mechanism, username: &'a str, password: &'a str) -> Self {
        Self { mechanism, username, password, authzid: None, claim_no_server_binding: false, corrupt_proof: false }
    }
}

/// Result of a successful SCRAM exchange, for checks on server parameters.
#[derive(Clone, Debug, Default)]
pub struct SaslSuccess {
    pub iterations: Option<u32>,
    pub salt_len: Option<usize>,
}

fn auth_element(mechanism: &str, initial: Option<&[u8]>) -> String {
    let payload = match initial {
        Some([]) => "=".to_owned(),
        Some(data) => sasl::b64(data),
        None => String::new(),
    };
    format!("<auth xmlns='{}' mechanism='{mechanism}'>{payload}</auth>", ns::SASL)
}

fn sasl_failure(el: &Element) -> Error {
    let condition = el.elements().find(|c| c.ns() == ns::SASL && c.name() != "text").map(|c| c.name().to_owned()).unwrap_or_default();
    if !SASL_CONDITIONS.contains(&condition.as_str()) {
        return Error::Protocol(format!("SASL <failure/> without a defined condition (RFC 6120 6.5): {el}"));
    }
    Error::SaslFailure { condition, text: el.child_text("text", ns::SASL), element: Box::new(el.clone()) }
}

fn payload(el: &Element) -> Result<Vec<u8>, Error> {
    let t = el.text_content();
    let t = t.trim();
    if t.is_empty() || t == "=" {
        return Ok(Vec::new());
    }
    Ok(sasl::unb64(t)?)
}

/// Runs a SASL exchange on the current stream. On success the caller must
/// restart the stream.
pub async fn authenticate(stream: &mut XmppStream, req: &SaslRequest<'_>) -> Result<SaslSuccess, Error> {
    match req.mechanism {
        Mechanism::Plain => {
            let initial = sasl::plain_initial_response(req.authzid.unwrap_or(""), req.username, req.password)?;
            stream.send_raw(auth_element("PLAIN", Some(&initial))).await?;
            let reply = stream.next_element().await?;
            match (reply.name(), reply.ns()) {
                ("success", ns::SASL) => Ok(SaslSuccess::default()),
                ("failure", ns::SASL) => Err(sasl_failure(&reply)),
                _ => Err(Error::Protocol(format!("unexpected reply to PLAIN: {reply}"))),
            }
        }
        m => {
            let hash = match m {
                Mechanism::ScramSha1 | Mechanism::ScramSha1Plus => Hash::Sha1,
                _ => Hash::Sha256,
            };
            let binding = if req.claim_no_server_binding {
                ChannelBinding::ClientSupportsOnly
            } else if m.is_plus() {
                let data = stream.tls_exporter().ok_or_else(|| Error::Protocol("tls-exporter binding needs TLS 1.3".into()))?;
                ChannelBinding::Bound { kind: "tls-exporter".into(), data }
            } else {
                ChannelBinding::None
            };
            let mut scram = Scram::new(hash, req.username, req.password, binding)?;
            if let Some(a) = req.authzid {
                scram = scram.with_authzid(a);
            }
            let first = scram.client_first();
            stream.send_raw(auth_element(m.name(), Some(first.as_bytes()))).await?;

            let reply = stream.next_element().await?;
            if reply.is("failure", ns::SASL) {
                return Err(sasl_failure(&reply));
            }
            if !reply.is("challenge", ns::SASL) {
                return Err(Error::Protocol(format!("expected SCRAM challenge, got {reply}")));
            }
            let server_first =
                String::from_utf8(payload(&reply)?).map_err(|_| Error::Protocol("server-first-message is not UTF-8".into()))?;
            let fin = scram.client_final_with_proof(&server_first, req.corrupt_proof)?;
            stream.send_raw(format!("<response xmlns='{}'>{}</response>", ns::SASL, sasl::b64(fin.as_bytes()))).await?;

            // RFC 6120 6.3.10 lets the server-final-message arrive either as
            // additional data in <success/> or in a final <challenge/>.
            let mut reply = stream.next_element().await?;
            let mut server_final = None;
            if reply.is("challenge", ns::SASL) {
                server_final = Some(payload(&reply)?);
                stream.send_raw(format!("<response xmlns='{}'/>", ns::SASL)).await?;
                reply = stream.next_element().await?;
            }
            if reply.is("failure", ns::SASL) {
                return Err(sasl_failure(&reply));
            }
            if !reply.is("success", ns::SASL) {
                return Err(Error::Protocol(format!("expected SASL success, got {reply}")));
            }
            let data = match server_final {
                Some(d) => d,
                None => payload(&reply)?,
            };
            let text = String::from_utf8(data).map_err(|_| Error::Protocol("server-final is not UTF-8".into()))?;
            scram.verify_server_final(&text)?;
            Ok(SaslSuccess { iterations: scram.server_iterations, salt_len: scram.server_salt.as_ref().map(Vec::len) })
        }
    }
}

/// Picks the mechanism used for ordinary logins: the strongest offered
/// mechanism that does not need channel binding.
pub fn default_mechanism(offered: &[String]) -> Option<Mechanism> {
    Mechanism::PREFERENCE.into_iter().filter(|m| !m.is_plus()).find(|m| offered.iter().any(|o| o == m.name()))
}

/// Restarts the stream after SASL success and reads the new features.
pub async fn restart(stream: &mut XmppStream) -> Result<(), Error> {
    stream.reset_parser()?;
    stream.header = None;
    stream.features = None;
    stream.open().await
}

/// Sends a bind request and returns the raw response.
pub async fn bind_raw(stream: &mut XmppStream, resource: Option<&str>) -> Result<Element, Error> {
    let id = crate::random_token(8);
    let mut bind = Element::new("bind", ns::BIND);
    if let Some(r) = resource {
        bind = bind.child(Element::new("resource", ns::BIND).text(r));
    }
    let iq = Element::new("iq", ns::CLIENT).attr("type", "set").attr("id", id.as_str()).child(bind);
    stream.send(&iq).await?;
    loop {
        let el = stream.next_element().await?;
        if el.is("iq", ns::CLIENT) && el.get_attr("id") == Some(id.as_str()) {
            return Ok(el);
        }
    }
}

/// Binds a resource and returns the full JID the server assigned.
pub async fn bind(stream: &mut XmppStream, resource: Option<&str>) -> Result<String, Error> {
    let reply = bind_raw(stream, resource).await?;
    if reply.get_attr("type") != Some("result") {
        return Err(Error::Protocol(format!("resource binding failed: {reply}")));
    }
    reply
        .find("bind", ns::BIND)
        .and_then(|b| b.child_text("jid", ns::BIND))
        .map(|j| j.trim().to_owned())
        .ok_or_else(|| Error::Protocol(format!("bind result has no <jid/> (RFC 6120 7.6.1): {reply}")))
}

/// Performs the legacy RFC 3921 session request if the server marks it as
/// required. RFC 6120 dropped it, but some servers still advertise it.
pub async fn maybe_session(stream: &mut XmppStream) -> Result<(), Error> {
    let Some(f) = stream.feature("session", ns::SESSION) else {
        return Ok(());
    };
    if f.find("optional", ns::SESSION).is_some() {
        return Ok(());
    }
    let id = crate::random_token(8);
    let iq = Element::new("iq", ns::CLIENT).attr("type", "set").attr("id", id.as_str()).child(Element::new("session", ns::SESSION));
    stream.send(&iq).await?;
    loop {
        let el = stream.next_element().await?;
        if el.get_attr("id") == Some(id.as_str()) {
            return match el.get_attr("type") {
                Some("result") => Ok(()),
                _ => Err(Error::Protocol(format!("session establishment failed: {el}"))),
            };
        }
    }
}
