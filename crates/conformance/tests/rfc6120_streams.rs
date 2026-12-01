//! RFC 6120 section 4 (XML streams) and section 11 (XML usage).

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use xmpp_conformance::xml::StreamEvent;
use xmpp_conformance::{Error, XmppStream, conformance_test, ns, stanza, stream::StreamErrorReport};

fn header_for(to: &str, stream_ns: &str, content_ns: &str, version: &str) -> String {
    format!(
        "<?xml version='1.0'?><stream:stream to='{to}' version='{version}' xml:lang='en' \
         xmlns='{content_ns}' xmlns:stream='{stream_ns}'>"
    )
}

/// RFC 6120 4.9.1.1: a stream error is followed by the closing tag and then
/// the end of the TCP connection.
/// An empty `conditions` list accepts any defined condition.
fn assert_error_then_close(report: &StreamErrorReport, conditions: &[&str]) -> anyhow::Result<()> {
    ensure!(
        conditions.is_empty() || conditions.contains(&report.error.condition.as_str()),
        "expected stream error {conditions:?}, got <{}/>",
        report.error.condition
    );
    ensure!(report.sent_close_tag, "RFC 6120 4.9.1.1: server MUST close the stream (</stream:stream>) after a stream error");
    ensure!(report.closed_connection, "RFC 6120 4.4: server must terminate the TCP connection after closing the stream");
    Ok(())
}

async fn open_session_stream(ctx: &xmpp_conformance::Ctx) -> anyhow::Result<xmpp_conformance::Session> {
    ctx.login(0).await
}

conformance_test!(response_header_carries_required_attributes, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.open().await?;
    let h = s.header.clone().context("no header")?;
    ensure!(h.qname.starts_with("stream") || h.element_ns == ns::STREAM, "unexpected header element {h:?}");
    ensure!(
        h.default_ns.as_deref() == Some(ns::CLIENT),
        "RFC 6120 4.8.2: response content namespace MUST match the initial stream (jabber:client), got {:?}",
        h.default_ns
    );
    let id = h.id().context("RFC 6120 4.7.3: response stream header MUST include 'id'")?;
    ensure!(!id.is_empty(), "RFC 6120 4.7.3: stream id must not be empty");
    ensure!(
        h.from() == Some(ctx.cfg.domain.as_str()),
        "RFC 6120 4.7.1: response header MUST include 'from' set to the server domain {:?}, got {:?}",
        ctx.cfg.domain,
        h.from()
    );
    ensure!(h.version() == Some("1.0"), "RFC 6120 4.7.5: response version MUST be 1.0, got {:?}", h.version());
    ensure!(s.features.is_some(), "RFC 6120 4.3.2: features MUST follow the response header");
    Ok(())
});

conformance_test!(stream_ids_are_unique_across_connections, accounts = 0, |ctx| {
    let mut ids = HashSet::new();
    for _ in 0..8 {
        let mut s = ctx.tcp().await?;
        s.open().await?;
        let id = s.header.as_ref().and_then(|h| h.id()).context("missing id")?.to_owned();
        ensure!(ids.insert(id.clone()), "RFC 6120 4.7.3: stream id {id:?} was reused across connections");
        let _ = s.close().await;
    }
    Ok(())
});

conformance_test!(client_supplied_stream_id_is_ignored, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    let header = XmppStream::initial_header(&ctx.cfg.domain).replace("version='1.0'", "version='1.0' id='client-chosen-id'");
    s.send_raw(header).await?;
    let h = s.read_header().await?.clone();
    ensure!(
        h.id() != Some("client-chosen-id"),
        "RFC 6120 4.7.3: the receiving entity MUST ignore an 'id' in the initial header and generate its own"
    );
    Ok(())
});

conformance_test!(stream_restart_generates_new_stream_id, accounts = 1, |ctx| {
    let mut s = ctx.tcp().await?;
    s.open().await?;
    let first = s.header.as_ref().and_then(|h| h.id()).context("missing id")?.to_owned();
    s.starttls().await?;
    let second = s.header.as_ref().and_then(|h| h.id()).context("missing id")?.to_owned();
    let a = ctx.account(0).clone();
    let mech = xmpp_conformance::negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    xmpp_conformance::negotiate::authenticate(&mut s, &xmpp_conformance::negotiate::SaslRequest::new(mech, &a.localpart, &a.password))
        .await?;
    xmpp_conformance::negotiate::restart(&mut s).await?;
    let third = s.header.as_ref().and_then(|h| h.id()).context("missing id")?.to_owned();
    ensure!(
        first != second && second != third && first != third,
        "RFC 6120 4.3.3: a stream restart MUST generate a new stream id ({first:?}, {second:?}, {third:?})"
    );
    Ok(())
});

conformance_test!(header_without_xml_declaration_is_accepted, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    let header = XmppStream::initial_header(&ctx.cfg.domain).replace("<?xml version='1.0'?>", "");
    s.send_raw(header).await?;
    s.read_header().await?;
    s.read_features().await.context("RFC 6120 11.5: the XML declaration is optional (SHOULD), so its absence must not break the stream")?;
    Ok(())
});

conformance_test!(prefix_free_canonicalization_is_supported, accounts = 1, |ctx| {
    // RFC 6120 4.8.2: instead of a default content namespace, a client MAY
    // qualify each first-level element explicitly.
    let mut s = ctx.tcp().await?;
    let header = format!("<?xml version='1.0'?><stream:stream to='{}' version='1.0' xmlns:stream='{}'>", ctx.cfg.domain, ns::STREAM);
    s.send_raw(header).await?;
    s.read_header().await?;
    s.read_features().await?;
    ensure!(s.feature("starttls", ns::TLS).is_some() || s.is_tls(), "expected STARTTLS to be offered");
    Ok(())
});

conformance_test!(unknown_host_gets_host_unknown, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.send_raw(XmppStream::initial_header("unknown-host.invalid")).await?;
    let report = s.expect_stream_error().await?;
    assert_error_then_close(&report, &["host-unknown"])?;
    if let Some(h) = &s.header {
        ensure!(
            h.from() != Some("unknown-host.invalid"),
            "RFC 6120 4.9.1.3: 'from' must be an authoritative name of the server or empty, not the unknown host"
        );
    }
    Ok(())
});

conformance_test!(wrong_stream_namespace_gets_invalid_namespace, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.send_raw(header_for(&ctx.cfg.domain, "http://wrong.namespace.example.org/", ns::CLIENT, "1.0")).await?;
    let report = s.expect_stream_error().await?;
    assert_error_then_close(&report, &["invalid-namespace"])
});

conformance_test!(unsupported_content_namespace_gets_invalid_namespace, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.send_raw(header_for(&ctx.cfg.domain, ns::STREAM, "jabber:unsupported", "1.0")).await?;
    let report = s.expect_stream_error().await?;
    assert_error_then_close(&report, &["invalid-namespace"])
});

conformance_test!(higher_minor_version_is_answered_with_1_0, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.send_raw(header_for(&ctx.cfg.domain, ns::STREAM, ns::CLIENT, "1.1")).await?;
    let h = s.read_header().await?;
    ensure!(h.version() == Some("1.0"), "RFC 6120 4.7.5: response version MUST be the lower of both versions (1.0), got {:?}", h.version());
    Ok(())
});

conformance_test!(higher_major_version_is_downgraded_or_rejected, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.send_raw(header_for(&ctx.cfg.domain, ns::STREAM, ns::CLIENT, "11.0")).await?;
    match s.next_event().await? {
        StreamEvent::Header(h) if h.version() == Some("1.0") => {
            // Either the server proceeds at 1.0, or it reports unsupported-version.
            if let Ok(StreamEvent::Element(e)) = s.next_event().await
                && e.is("error", ns::STREAM)
            {
                let err = xmpp_conformance::error::StreamError::parse(&e)?;
                ensure!(err.condition == "unsupported-version", "unexpected stream error {err:?}");
            }
            Ok(())
        }
        StreamEvent::Header(h) => bail!("RFC 6120 4.7.5: response version must be 1.0 (the lower one), got {:?}", h.version()),
        other => bail!("expected a response header, got {other:?}"),
    }
});

conformance_test!(stanza_before_tls_is_not_authorized, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.open().await?;
    s.send(&stanza::message(&format!("someone@{}", ctx.cfg.domain), "chat", "too early")).await?;
    let report = s.expect_stream_error().await?;
    assert_error_then_close(&report, &["not-authorized"])
});

conformance_test!(stanza_after_tls_before_sasl_is_not_authorized, accounts = 0, |ctx| {
    let mut s = ctx.secured().await?;
    let iq = stanza::iq_get(Some(&ctx.cfg.domain), stanza::query(ns::DISCO_INFO)).attr("id", "early");
    s.send(&iq).await?;
    let report = s.expect_stream_error().await?;
    assert_error_then_close(&report, &["not-authorized"])
});

conformance_test!(stanza_after_sasl_before_bind_is_not_authorized, accounts = 1, |ctx| {
    let mut s = ctx.secured().await?;
    let a = ctx.account(0).clone();
    let mech = xmpp_conformance::negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    xmpp_conformance::negotiate::authenticate(&mut s, &xmpp_conformance::negotiate::SaslRequest::new(mech, &a.localpart, &a.password))
        .await?;
    xmpp_conformance::negotiate::restart(&mut s).await?;
    s.send(&stanza::message(&a.bare(), "chat", "before bind")).await?;
    let report = s.expect_stream_error().await.context("RFC 6120 7.1: stanzas before resource binding MUST be rejected")?;
    assert_error_then_close(&report, &["not-authorized"])
});

conformance_test!(malformed_xml_gets_not_well_formed, accounts = 1, |ctx| {
    let mut s = open_session_stream(&ctx).await?;
    s.send_raw("<message><body>No closing tag!</message>").await?;
    let report = s.stream.expect_stream_error().await?;
    // RFC 6120 11.3 rule 2 requires <not-well-formed/>; 4.9.3.1 lets
    // bad-format stand in for the more specific XML errors.
    assert_error_then_close(&report, &["not-well-formed", "bad-format"])
});

conformance_test!(xml_comment_gets_restricted_xml, accounts = 1, |ctx| {
    let mut s = open_session_stream(&ctx).await?;
    s.send_raw("<!-- comments are not allowed -->").await?;
    let report = s.stream.expect_stream_error().await?;
    // RFC 6120 11.1: MUST close with a stream error, which SHOULD be
    // restricted-xml (bad-format is explicitly tolerated).
    assert_error_then_close(&report, &[])?;
    ctx.should(
        ["restricted-xml", "bad-format"].contains(&report.error.condition.as_str()),
        format!("RFC 6120 11.1: the stream error SHOULD be <restricted-xml/>, got <{}/>", report.error.condition),
    )
});

conformance_test!(processing_instruction_gets_restricted_xml, accounts = 1, |ctx| {
    let mut s = open_session_stream(&ctx).await?;
    s.send_raw(format!("<message to='{}'><?evil data?><body>x</body></message>", s.bare())).await?;
    let report = s.stream.expect_stream_error().await?;
    // RFC 6120 11.1: MUST close with a stream error, which SHOULD be
    // restricted-xml (bad-format is explicitly tolerated).
    assert_error_then_close(&report, &[])?;
    ctx.should(
        ["restricted-xml", "bad-format"].contains(&report.error.condition.as_str()),
        format!("RFC 6120 11.1: the stream error SHOULD be <restricted-xml/>, got <{}/>", report.error.condition),
    )
});

conformance_test!(dtd_gets_restricted_xml, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    let header = XmppStream::initial_header(&ctx.cfg.domain)
        .replace("<?xml version='1.0'?>", "<?xml version='1.0'?><!DOCTYPE stream:stream [<!ENTITY boom 'boom'>]>");
    s.send_raw(header).await?;
    let report = s.expect_stream_error().await?;
    assert_error_then_close(&report, &[])?;
    ctx.should(
        ["restricted-xml", "bad-format"].contains(&report.error.condition.as_str()),
        format!("RFC 6120 11.1: the stream error SHOULD be <restricted-xml/>, got <{}/>", report.error.condition),
    )
});

conformance_test!(undefined_entity_reference_is_rejected, accounts = 1, |ctx| {
    let mut s = open_session_stream(&ctx).await?;
    s.send_raw(format!("<message to='{}'><body>&custom;</body></message>", s.bare())).await?;
    let report = s.stream.expect_stream_error().await?;
    assert_error_then_close(&report, &[])?;
    ctx.should(
        ["restricted-xml", "bad-format", "not-well-formed"].contains(&report.error.condition.as_str()),
        format!("RFC 6120 11.1: an undefined entity SHOULD get <restricted-xml/>, got <{}/>", report.error.condition),
    )
});

conformance_test!(non_utf8_data_gets_unsupported_encoding, accounts = 1, |ctx| {
    let mut s = open_session_stream(&ctx).await?;
    let mut raw = format!("<message to='{}'><body>", s.bare()).into_bytes();
    raw.extend_from_slice(b"\xc3\x28\xff\xfe");
    raw.extend_from_slice(b"</body></message>");
    s.send_raw(raw).await?;
    let report = s.stream.expect_stream_error().await?;
    // RFC 6120 11.6: MUST close with a stream error, which SHOULD be
    // unsupported-encoding (bad-format is explicitly tolerated).
    assert_error_then_close(&report, &[])?;
    ctx.should(
        ["unsupported-encoding", "bad-format"].contains(&report.error.condition.as_str()),
        format!("RFC 6120 11.6: the stream error SHOULD be <unsupported-encoding/>, got <{}/>", report.error.condition),
    )
});

conformance_test!(unknown_first_level_element_gets_unsupported_stanza_type, accounts = 1, |ctx| {
    // RFC 6120 4.8.4: the server MUST either ignore the element or close
    // the stream with an error, which SHOULD be unsupported-stanza-type.
    let mut s = open_session_stream(&ctx).await?;
    s.send_raw("<gossip xmlns='jabber:client'/>").await?;
    match s.barrier().await {
        Ok(()) => Ok(()),
        Err(e) => {
            let Some(Error::Stream(err)) = e.downcast_ref::<Error>() else {
                return Err(e.context("RFC 6120 4.8.4: expected the element to be ignored or a stream error"));
            };
            ctx.should(
                err.condition == "unsupported-stanza-type",
                format!("RFC 6120 4.8.4: the stream error SHOULD be <unsupported-stanza-type/>, got <{}/>", err.condition),
            )
        }
    }
});

conformance_test!(whitespace_keepalives_are_accepted, accounts = 1, |ctx| {
    let mut s = open_session_stream(&ctx).await?;
    for _ in 0..5 {
        s.send_raw(" \n\t \r\n").await?;
    }
    s.barrier().await.context("RFC 6120 4.6.1: whitespace between stanzas MUST be accepted")?;
    Ok(())
});

conformance_test!(stanza_split_across_many_writes_is_reassembled, accounts = 1, |ctx| {
    let mut s = open_session_stream(&ctx).await?;
    let iq = stanza::iq_get(Some(&ctx.cfg.domain), stanza::query(ns::DISCO_INFO)).attr("id", "fragmented");
    let raw = iq.to_xml_in(ns::CLIENT);
    s.stream.send_fragmented(raw.as_bytes(), 3, Duration::from_millis(5)).await?;
    let resp = s.recv_matching("response to fragmented iq", |e| e.get_attr("id") == Some("fragmented")).await?;
    stanza::expect_result(&resp)
});

conformance_test!(pipelined_stanzas_are_answered_in_order, accounts = 1, |ctx| {
    let mut s = open_session_stream(&ctx).await?;
    let mut batch = String::new();
    for i in 0..10 {
        let iq = stanza::iq_get(Some(&ctx.cfg.domain), stanza::query(ns::DISCO_INFO)).attr("id", format!("p{i}"));
        batch.push_str(&iq.to_xml_in(ns::CLIENT));
    }
    s.send_raw(batch).await?;
    let mut seen = Vec::new();
    while seen.len() < 10 {
        let el = s.recv().await?;
        if el.name() == "iq" && el.get_attr("id").is_some_and(|id| id.starts_with('p')) {
            stanza::expect_result(&el)?;
            seen.push(el.get_attr("id").unwrap_or_default().to_owned());
        }
    }
    let expected: Vec<String> = (0..10).map(|i| format!("p{i}")).collect();
    ensure!(seen == expected, "RFC 6120 10.1: stanzas from one stream must be processed in order, got {seen:?}");
    Ok(())
});

conformance_test!(closing_the_stream_is_reciprocated, accounts = 1, |ctx| {
    let mut s = open_session_stream(&ctx).await?;
    let replied = s.stream.close().await?;
    ensure!(replied, "RFC 6120 4.4: the server should close its own stream when the client closes the stream");
    ensure!(s.stream.wait_closed(ctx.cfg.timeout).await, "server did not close the TCP connection after both streams closed");
    Ok(())
});

conformance_test!(stream_errors_use_defined_syntax, accounts = 0, |ctx| {
    // Any stream error above already goes through StreamError::parse, which
    // enforces RFC 6120 4.9.2. This test additionally checks the optional
    // <text/> element, which must be in the streams namespace.
    let mut s = ctx.tcp().await?;
    s.send_raw(XmppStream::initial_header("unknown-host.invalid")).await?;
    let report = s.expect_stream_error().await?;
    for child in report.error.element.elements() {
        ensure!(
            child.ns() == ns::STREAM_ERRORS || child.name() != "text",
            "RFC 6120 4.9.2: <text/> in a stream error must be qualified by {}",
            ns::STREAM_ERRORS
        );
    }
    Ok(())
});

conformance_test!(server_does_not_answer_before_header_completes, accounts = 0, |ctx| {
    // A header split across writes must not be treated as complete early.
    let mut s = ctx.tcp().await?;
    let header = XmppStream::initial_header(&ctx.cfg.domain);
    s.send_fragmented(header.as_bytes(), 7, Duration::from_millis(3)).await?;
    s.read_header().await?;
    s.read_features().await?;
    match s.close().await {
        Ok(_) | Err(Error::ConnectionClosed) => Ok(()),
        Err(e) => Err(e.into()),
    }
});
