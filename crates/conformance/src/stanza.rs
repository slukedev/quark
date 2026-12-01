//! Stanza builders and checks for the generic stanza rules of RFC 6120
//! section 8.

use anyhow::{anyhow, bail, ensure};

use crate::error::STANZA_CONDITIONS;
use crate::ns;
use crate::xml::Element;

pub fn iq(kind: &str, to: Option<&str>, payload: Element) -> Element {
    Element::new("iq", ns::CLIENT).attr("type", kind).attr_opt("to", to).child(payload)
}

pub fn iq_get(to: Option<&str>, payload: Element) -> Element {
    iq("get", to, payload)
}

pub fn iq_set(to: Option<&str>, payload: Element) -> Element {
    iq("set", to, payload)
}

pub fn query(ns: &str) -> Element {
    Element::new("query", ns)
}

pub fn message(to: &str, kind: &str, body: &str) -> Element {
    Element::new("message", ns::CLIENT)
        .attr("to", to)
        .attr("type", kind)
        .attr("id", crate::random_token(8))
        .child(Element::new("body", ns::CLIENT).text(body))
}

pub fn presence() -> Element {
    Element::new("presence", ns::CLIENT)
}

pub fn presence_to(to: &str, kind: Option<&str>) -> Element {
    presence().attr("to", to).attr_opt("type", kind)
}

pub fn is_stanza(el: &Element) -> bool {
    el.ns() == ns::CLIENT && matches!(el.name(), "message" | "presence" | "iq")
}

pub fn kind(el: &Element) -> Option<&str> {
    el.get_attr("type")
}

pub fn body(el: &Element) -> Option<String> {
    el.child_text("body", ns::CLIENT)
}

/// A parsed stanza error, already checked against RFC 6120 section 8.3.2.
#[derive(Clone, Debug)]
pub struct StanzaError {
    pub error_type: String,
    pub condition: String,
    pub text: Option<String>,
    pub element: Element,
}

/// Parses and validates the `<error/>` of an error stanza.
pub fn stanza_error(st: &Element) -> anyhow::Result<StanzaError> {
    ensure!(kind(st) == Some("error"), "expected an error stanza, got {st}");
    let errors: Vec<&Element> = st.find_all("error", ns::CLIENT).collect();
    let [err] = errors.as_slice() else {
        bail!("error stanza must contain exactly one <error/> child (RFC 6120 8.3.1 rule 4): {st}");
    };
    let error_type = err.get_attr("type").ok_or_else(|| anyhow!("<error/> lacks the required 'type' attribute (RFC 6120 8.3.2): {st}"))?;
    ensure!(
        matches!(error_type, "auth" | "cancel" | "continue" | "modify" | "wait"),
        "<error type='{error_type}'/> is not a defined error type (RFC 6120 8.3.2): {st}"
    );
    let conditions: Vec<&Element> = err.elements().filter(|c| c.ns() == ns::STANZA_ERRORS && c.name() != "text").collect();
    let [condition] = conditions.as_slice() else {
        bail!("<error/> must contain exactly one defined condition (RFC 6120 8.3.2): {st}");
    };
    ensure!(STANZA_CONDITIONS.contains(&condition.name()), "<{}/> is not a defined stanza error condition: {st}", condition.name());
    Ok(StanzaError {
        error_type: error_type.to_owned(),
        condition: condition.name().to_owned(),
        text: err.child_text("text", ns::STANZA_ERRORS),
        element: st.clone(),
    })
}

/// Asserts the stanza is an error with the given condition.
pub fn expect_error(st: &Element, condition: &str) -> anyhow::Result<StanzaError> {
    let e = stanza_error(st)?;
    ensure!(e.condition == condition, "expected <{condition}/>, got <{}/>: {st}", e.condition);
    Ok(e)
}

/// Asserts the stanza is an error with one of the given conditions.
pub fn expect_error_in(st: &Element, conditions: &[&str]) -> anyhow::Result<StanzaError> {
    let e = stanza_error(st)?;
    ensure!(conditions.contains(&e.condition.as_str()), "expected one of {conditions:?}, got <{}/>: {st}", e.condition);
    Ok(e)
}

/// Asserts an IQ response is a result.
pub fn expect_result(st: &Element) -> anyhow::Result<()> {
    ensure!(st.name() == "iq", "expected an iq, got {st}");
    match kind(st) {
        Some("result") => Ok(()),
        Some("error") => {
            let e = stanza_error(st)?;
            bail!("expected an IQ result, got error <{}/>: {st}", e.condition)
        }
        _ => bail!("expected an IQ result, got {st}"),
    }
}
