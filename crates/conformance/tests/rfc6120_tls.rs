//! RFC 6120 section 5 (STARTTLS), RFC 7590 (TLS in XMPP) and XEP-0368
//! (Direct TLS).

use anyhow::{Context, ensure};
use xmpp_conformance::tls::TlsOptions;
use xmpp_conformance::{LoginOptions, XmppStream, area, conformance_test, ns, require_area};

conformance_test!(starttls_is_offered_on_the_initial_stream, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.open().await?;
    ensure!(
        s.feature("starttls", ns::TLS).is_some(),
        "RFC 7590 / RFC 6120 5.1: the server MUST support and offer STARTTLS; features were {:?}",
        s.features
    );
    Ok(())
});

conformance_test!(bind_is_not_offered_before_authentication, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.open().await?;
    ensure!(s.feature("bind", ns::BIND).is_none(), "RFC 6120 7.3.1: bind MUST NOT be offered before SASL: {:?}", s.features);
    s.starttls().await?;
    ensure!(s.feature("bind", ns::BIND).is_none(), "RFC 6120 7.3.1: bind MUST NOT be offered before SASL: {:?}", s.features);
    Ok(())
});

conformance_test!(secured_stream_offers_sasl_and_not_starttls_again, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.open().await?;
    s.starttls().await?;
    ensure!(
        s.feature("starttls", ns::TLS).is_none(),
        "RFC 6120 5.4.3.3: after TLS the server MUST NOT offer STARTTLS again: {:?}",
        s.features
    );
    ensure!(!s.mechanisms().is_empty(), "RFC 6120 6.4.1: the server MUST offer SASL mechanisms after TLS: {:?}", s.features);
    Ok(())
});

conformance_test!(tls_1_2_is_supported, accounts = 0, |ctx| {
    let mut s = ctx.tcp().await?;
    s.open().await?;
    let opts = TlsOptions { versions: Some(vec![&rustls::version::TLS12]), ..TlsOptions::default() };
    s.starttls_with(&opts).await.context("RFC 7590 3.1: servers MUST support TLS 1.2")?;
    ensure!(s.tls_version() == Some(rustls::ProtocolVersion::TLSv1_2), "negotiated {:?}", s.tls_version());
    Ok(())
});

conformance_test!(certificate_is_valid_for_the_domain, accounts = 0, |ctx| {
    if ctx.cfg.tls_insecure {
        eprintln!("SKIP {}: XMPP_TLS_INSECURE is set", ctx.name);
        return Ok(());
    }
    let mut s = ctx.tcp().await?;
    s.open().await?;
    let opts = TlsOptions { force_verify: true, ..TlsOptions::default() };
    s.starttls_with(&opts)
        .await
        .context("RFC 6120 13.7.2 / RFC 7590: the certificate must chain to a trusted root and name the XMPP domain")?;
    Ok(())
});

conformance_test!(server_sends_nothing_between_proceed_and_handshake, accounts = 0, |ctx| {
    // XmppStream::upgrade_tls refuses to continue if plaintext bytes follow
    // <proceed/>, which would be an injection vector.
    let mut s = ctx.tcp().await?;
    s.open().await?;
    s.starttls().await?;
    ensure!(s.is_tls(), "stream is not encrypted after STARTTLS");
    Ok(())
});

conformance_test!(direct_tls_carries_a_full_session, accounts = 1, |ctx| {
    require_area!(ctx, area::DIRECT_TLS, ctx.cfg.direct_tls_port.is_some());
    let port = ctx.cfg.direct_tls_port.context("no port")?;
    let mut raw = XmppStream::connect_direct_tls(ctx.cfg.clone(), port).await?;
    raw.open().await?;
    ensure!(
        raw.feature("starttls", ns::TLS).is_none(),
        "XEP-0368: a Direct TLS stream is already encrypted and must not offer STARTTLS: {:?}",
        raw.features
    );
    if let Some(alpn) = raw.alpn() {
        ensure!(alpn == b"xmpp-client", "XEP-0368: unexpected ALPN protocol {:?}", String::from_utf8_lossy(&alpn));
    }
    drop(raw);
    let opts = LoginOptions { direct_tls_port: Some(port), ..LoginOptions::default() };
    let mut s = ctx.login_with(0, &opts).await?;
    s.barrier().await?;
    Ok(())
});
