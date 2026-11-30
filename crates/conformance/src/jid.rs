//! Minimal JID handling for comparing addresses the server sends back.
//! Validation of addresses is the server's job and is what the tests check,
//! so this type only splits and joins.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Jid {
    pub local: Option<String>,
    pub domain: String,
    pub resource: Option<String>,
}

impl Jid {
    /// Splits per RFC 7622 section 3.1: the resource starts at the first '/',
    /// the localpart ends at the first '@' before it.
    pub fn parse(s: &str) -> Option<Self> {
        let (rest, resource) = match s.split_once('/') {
            Some((r, res)) => (r, Some(res.to_owned())),
            None => (s, None),
        };
        let (local, domain) = match rest.split_once('@') {
            Some((l, d)) => (Some(l.to_owned()), d),
            None => (None, rest),
        };
        if domain.is_empty() || local.as_deref() == Some("") || resource.as_deref() == Some("") {
            return None;
        }
        Some(Self { local, domain: domain.to_owned(), resource })
    }

    pub fn bare(&self) -> Jid {
        Jid { resource: None, ..self.clone() }
    }
}

impl fmt::Display for Jid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(l) = &self.local {
            write!(f, "{l}@")?;
        }
        f.write_str(&self.domain)?;
        if let Some(r) = &self.resource {
            write!(f, "/{r}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_per_rfc7622_precedence() {
        let j = Jid::parse("a@b/c@d/e").unwrap();
        assert_eq!((j.local.as_deref(), j.domain.as_str(), j.resource.as_deref()), (Some("a"), "b", Some("c@d/e")));
        let d = Jid::parse("example.com/x@y").unwrap();
        assert_eq!((d.local, d.domain.as_str(), d.resource.as_deref()), (None, "example.com", Some("x@y")));
        for bad in ["", "@b", "a@", "a@b/", "/r"] {
            assert_eq!(Jid::parse(bad), None, "{bad}");
        }
        assert_eq!(Jid::parse("a@b/r").unwrap().bare().to_string(), "a@b");
    }
}
