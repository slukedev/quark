//! HTTP File Upload (XEP-0363): discovery, slots, PUT, GET with ranges, limits and expiry.

use std::net::SocketAddr;
use std::time::Duration;

use quark_testkit::quark_core::{ns, Element};
use quark_testkit::{http_request, https_request, https_stream, parse_http_response, Client, HttpResponse, Options, TestServer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

const SERVICE: &str = "upload.quark.test";

fn slot_request(name: &str, size: u64, ctype: Option<&str>) -> Element {
    Element::new("request", ns::HTTP_UPLOAD).attr_set("filename", name).attr_set("size", size.to_string()).attr_opt("content-type", ctype)
}

/// (put path, get path) from a slot, relative to the web listener.
async fn slot(c: &mut Client, name: &str, size: u64, ctype: Option<&str>) -> anyhow::Result<(String, String)> {
    let r = c.iq_get(Some(SERVICE), slot_request(name, size, ctype)).await?;
    anyhow::ensure!(r.attr("type") == Some("result"), "slot refused: {r}");
    let slot = r.get_child("slot", ns::HTTP_UPLOAD).expect("a slot");
    let put = slot.get_child("put", ns::HTTP_UPLOAD).and_then(|p| p.attr("url")).expect("a put url");
    let get = slot.get_child("get", ns::HTTP_UPLOAD).and_then(|p| p.attr("url")).expect("a get url");
    let strip = |u: &str| u.strip_prefix("https://quark.test").expect("urls on the domain").to_string();
    Ok((strip(put), strip(get)))
}

fn error_condition(r: &Element) -> Option<String> {
    r.get_child("error", ns::CLIENT)?.children().find(|c| c.ns() == ns::STANZAS && c.name() != "text").map(|c| c.name().to_string())
}

#[tokio::test]
async fn the_upload_service_is_discoverable() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let items = alice.iq_get(Some(s.domain()), Element::new("query", ns::DISCO_ITEMS)).await?;
    let q = items.get_child("query", ns::DISCO_ITEMS).unwrap();
    assert!(q.children().any(|i| i.attr("jid") == Some(SERVICE)), "{items}");

    let info = alice.iq_get(Some(SERVICE), Element::new("query", ns::DISCO_INFO)).await?;
    let q = info.get_child("query", ns::DISCO_INFO).unwrap();
    assert!(q.children().any(|c| c.name() == "identity" && c.attr("category") == Some("store") && c.attr("type") == Some("file")));
    assert!(q.children().any(|c| c.name() == "feature" && c.attr("var") == Some(ns::HTTP_UPLOAD)));
    let form = q.get_child("x", ns::DATA_FORMS).expect("the size form");
    let max = form.children().find(|f| f.attr("var") == Some("max-file-size")).and_then(|f| f.child_text("value", ns::DATA_FORMS));
    assert_eq!(max.as_deref(), Some("104857600"));
    // Conversations uploads full-size avatars only when `#profile` is listed.
    for purpose in ["profile", "message"] {
        let var = format!("urn:xmpp:http:upload:purpose:0#{purpose}");
        assert!(q.children().any(|c| c.name() == "feature" && c.attr("var") == Some(var.as_str())), "{info}");
    }
    Ok(())
}

#[tokio::test]
async fn slot_requests_with_a_purpose_are_granted() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    for purpose in ["profile", "message"] {
        let req = slot_request("avatar.jpg", 1000, Some("image/jpeg")).child(Element::new(purpose, "urn:xmpp:http:upload:purpose:0"));
        let r = alice.iq_get(Some(SERVICE), req).await?;
        assert!(r.has_child("slot", ns::HTTP_UPLOAD), "{r}");
    }
    Ok(())
}

#[tokio::test]
async fn upload_then_download_with_ranges_and_caching() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
    let (put, get) = slot(&mut alice, "../Holiday notes ü.txt", data.len() as u64, Some("text/plain")).await?;
    assert!(get.starts_with("/upload/"));
    assert!(get.ends_with("/Holiday%20notes%20%C3%BC.txt"), "the name is cleaned and encoded: {get}");

    // Nothing to fetch until it's uploaded.
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.status, 404);
    let r = http_request(s.web(), "PUT", &put, &[("Content-Type", "text/plain")], &data).await?;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));

    let r = http_request(s.web(), "GET", &get, &[], b"").await?;
    assert_eq!(r.status, 200);
    assert_eq!(r.body, data);
    assert_eq!(r.header("content-type"), Some("text/plain"));
    assert_eq!(r.header("content-length"), Some("10000"));
    assert_eq!(r.header("accept-ranges"), Some("bytes"));
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert!(r.header("cache-control").is_some_and(|c| c.contains("max-age=")));
    assert!(r
        .header("content-disposition")
        .is_some_and(|d| d.starts_with("inline") && d.contains("filename*=UTF-8''Holiday%20notes%20%C3%BC.txt")));
    let etag = r.header("etag").expect("an etag").to_string();

    let r = http_request(s.web(), "GET", &get, &[("Range", "bytes=100-199")], b"").await?;
    assert_eq!(r.status, 206);
    assert_eq!(r.body, &data[100..200]);
    assert_eq!(r.header("content-range"), Some("bytes 100-199/10000"));
    let r = http_request(s.web(), "GET", &get, &[("Range", "bytes=-10")], b"").await?;
    assert_eq!(r.body, &data[9990..]);
    let r = http_request(s.web(), "GET", &get, &[("Range", "bytes=20000-")], b"").await?;
    assert_eq!(r.status, 416);
    assert_eq!(r.header("content-range"), Some("bytes */10000"));

    let r = http_request(s.web(), "HEAD", &get, &[], b"").await?;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-length"), Some("10000"));
    let r = http_request(s.web(), "GET", &get, &[("If-None-Match", &etag)], b"").await?;
    assert_eq!(r.status, 304);
    assert!(r.body.is_empty());

    // A slot is good for one upload.
    let r = http_request(s.web(), "PUT", &put, &[("Content-Length", "10000")], b"").await?;
    assert_eq!(r.status, 409);
    Ok(())
}

#[tokio::test]
async fn uploads_must_match_their_slot() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let (put, get) = slot(&mut alice, "a.bin", 100, None).await?;

    let r = http_request(s.web(), "PUT", &put, &[("Content-Length", "99")], b"").await?;
    assert_eq!(r.status, 400, "a different length is refused before reading");
    let r = http_request(s.web(), "PUT", &put, &[("Content-Length", "101")], b"").await?;
    assert_eq!(r.status, 413);
    // Refused before the body is read, so these send only the headers.
    let announce = [("Content-Length", "100")];
    let forged = format!("{}0", put);
    assert_eq!(http_request(s.web(), "PUT", &forged, &announce, b"").await?.status, 403);
    let unsigned = put.split('?').next().unwrap().to_string();
    assert_eq!(http_request(s.web(), "PUT", &unsigned, &announce, b"").await?.status, 403);
    let renamed = put.replace("/a.bin?", "/b.bin?");
    assert_eq!(http_request(s.web(), "PUT", &renamed, &announce, b"").await?.status, 404);
    let r = http_request(s.web(), "PUT", &put, &[("Content-Type", "image/png")], &[0u8; 100]).await?;
    assert_eq!(r.status, 201, "octet-stream slots take any type: {}", r.text());
    assert_eq!(
        http_request(s.web(), "GET", &get, &[], b"").await?.header("content-disposition").map(|d| d.starts_with("attachment")),
        Some(true)
    );

    // Whatever type the PUT claims, the file is served with the slot's (and nosniff).
    let (put, get) = slot(&mut alice, "pic.jpg", 10, Some("image/jpeg")).await?;
    let r = http_request(s.web(), "PUT", &put, &[("Content-Type", "text/html")], b"<script>x</").await?;
    assert_eq!(r.status, 413, "eleven bytes for a ten-byte slot");
    let r = http_request(s.web(), "PUT", &put, &[("Content-Type", "text/html")], b"<b>x</b>!!").await?;
    assert_eq!(r.status, 201, "{}", r.text());
    let r = http_request(s.web(), "GET", &get, &[], b"").await?;
    assert_eq!((r.header("content-type"), r.header("x-content-type-options")), (Some("image/jpeg"), Some("nosniff")));

    assert_eq!(http_request(s.web(), "GET", "/upload/0123456789abcdef0123456789abcdef/x", &[], b"").await?.status, 404);
    assert_eq!(http_request(s.web(), "GET", "/upload/..%2F..%2Fquark.db/x", &[], b"").await?.status, 404);
    Ok(())
}

#[tokio::test]
async fn too_large_files_are_refused_with_the_limit() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let r = alice.iq_get(Some(SERVICE), slot_request("huge.mkv", 200 * 1024 * 1024, None)).await?;
    assert_eq!(error_condition(&r).as_deref(), Some("not-acceptable"));
    let max = r
        .get_child("error", ns::CLIENT)
        .and_then(|e| e.get_child("file-too-large", ns::HTTP_UPLOAD))
        .and_then(|f| f.child_text("max-file-size", ns::HTTP_UPLOAD));
    assert_eq!(max.as_deref(), Some("104857600"));
    let r = alice.iq_get(Some(SERVICE), slot_request("empty", 0, None)).await?;
    assert_eq!(error_condition(&r).as_deref(), Some("bad-request"));
    let r = alice.iq_get(Some(SERVICE), Element::new("request", ns::HTTP_UPLOAD).attr_set("size", "10")).await?;
    assert_eq!(error_condition(&r).as_deref(), Some("bad-request"));
    Ok(())
}

#[tokio::test]
async fn slots_count_against_the_quota() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    // The quota is twenty files of the largest size (2000 MiB here), and pending slots count.
    for i in 0..20 {
        slot(&mut alice, &format!("{i}.mp4"), 99 * 1024 * 1024, None).await?;
    }
    let r = alice.iq_get(Some(SERVICE), slot_request("20.mp4", 100 * 1024 * 1024, None)).await?;
    assert_eq!(error_condition(&r).as_deref(), Some("resource-constraint"), "{r}");
    // Small files still fit in what's left.
    slot(&mut alice, "note.txt", 1000, None).await?;
    Ok(())
}

#[tokio::test]
async fn slots_are_rate_limited_per_hour() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    s.add_user("bob", "password-b").await?;
    let mut alice = s.login("alice", "password-a").await?;
    for i in 0..60 {
        slot(&mut alice, &format!("{i}.txt"), 10, None).await?;
    }
    let r = alice.iq_get(Some(SERVICE), slot_request("61.txt", 10, None)).await?;
    assert_eq!(error_condition(&r).as_deref(), Some("resource-constraint"));
    let err = r.get_child("error", ns::CLIENT).unwrap();
    assert_eq!(err.attr("type"), Some("wait"));
    assert!(err.get_child("retry", ns::HTTP_UPLOAD).and_then(|x| x.attr("stamp")).is_some());
    // Other accounts aren't affected.
    let mut bob = s.login("bob", "password-b").await?;
    slot(&mut bob, "b.txt", 10, None).await?;
    Ok(())
}

#[tokio::test]
async fn files_expire_after_keep_days() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let (put, get) = slot(&mut alice, "old.txt", 5, None).await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[], b"hello").await?.status, 201);
    let token = get.split('/').nth(2).unwrap().to_string();
    let on_disk = s.srv.config().server.data_dir.join("uploads").join(&token);
    assert!(on_disk.exists());

    let now = quark_testkit::quark_core::time::now_ms();
    assert_eq!(quark::modules::upload::sweep(&s.srv, now + 86_400_000).await, 0, "still within 30 days");
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.status, 200);
    assert_eq!(quark::modules::upload::sweep(&s.srv, now + 31 * 86_400_000).await, 1);
    assert!(!on_disk.exists());
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.status, 404);
    Ok(())
}

#[tokio::test]
async fn files_of_deleted_accounts_are_swept() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let (put, get) = slot(&mut alice, "x.txt", 3, None).await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[], b"abc").await?.status, 201);
    drop(alice);
    s.srv.accounts.delete(s.domain(), "alice").await?;
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.status, 404);
    assert_eq!(quark::modules::upload::sweep(&s.srv, quark_testkit::quark_core::time::now_ms()).await, 1);
    Ok(())
}

/// A PUT that sends its headers and the first bytes of the body, and leaves the rest for later.
async fn start_put(addr: SocketAddr, path: &str, length: usize, first: &[u8]) -> anyhow::Result<TcpStream> {
    let mut tcp = TcpStream::connect(addr).await?;
    let head = format!("PUT {path} HTTP/1.1\r\nHost: quark.test\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n");
    tcp.write_all(head.as_bytes()).await?;
    tcp.write_all(first).await?;
    tcp.flush().await?;
    Ok(tcp)
}

/// PUTs `data` until it's taken (a slot given back by a dropped upload frees up shortly after).
async fn put_eventually(addr: SocketAddr, put: &str, data: &[u8]) -> anyhow::Result<u16> {
    let mut status = 0;
    for _ in 0..50 {
        status = http_request(addr, "PUT", put, &[], data).await?.status;
        if status == 201 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(status)
}

#[tokio::test]
async fn an_upload_cut_off_midway_gives_its_slot_back() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let data = vec![7u8; 1000];
    let (put, get) = slot(&mut alice, "a.bin", data.len() as u64, None).await?;
    let token = get.split('/').nth(2).unwrap().to_string();
    let part = s.srv.config().server.data_dir.join("uploads").join(format!(".{token}.part"));
    let tcp = start_put(s.web(), &put, data.len(), &data[..100]).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(part.exists(), "the upload is under way");
    // The phone loses its connection.
    drop(tcp);
    assert_eq!(put_eventually(s.web(), &put, &data).await?, 201, "the slot was given back, not left in use");
    assert!(!part.exists());
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.body, data);
    Ok(())
}

#[tokio::test]
async fn an_upload_dropped_by_a_shutdown_cleans_up_and_its_slot_works_after_a_restart() -> anyhow::Result<()> {
    let mut s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let data = vec![9u8; 1000];
    let (put, get) = slot(&mut alice, "a.bin", data.len() as u64, None).await?;
    let token = get.split('/').nth(2).unwrap().to_string();
    let part = s.srv.config().server.data_dir.join("uploads").join(format!(".{token}.part"));
    let _tcp = start_put(s.web(), &put, data.len(), &data[..100]).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(part.exists());
    // The server stops; after the drain the unfinished request is dropped, not answered.
    s.srv.shut_down();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while part.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(!part.exists(), "the dropped upload removed its partial file");
    s.restart().await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[], &data).await?.status, 201, "the slot is usable again");
    Ok(())
}

#[tokio::test]
async fn one_account_can_run_only_a_few_uploads_at_once() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    s.add_user("bob", "password-b").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let mut running = Vec::new();
    for i in 0..4 {
        let (put, _) = slot(&mut alice, &format!("{i}.bin"), 100, None).await?;
        running.push(start_put(s.web(), &put, 100, &[1; 10]).await?);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (put, _) = slot(&mut alice, "5.bin", 3, None).await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[], b"abc").await?.status, 429);
    let mut bob = s.login("bob", "password-b").await?;
    let (bobs, _) = slot(&mut bob, "b.bin", 3, None).await?;
    assert_eq!(http_request(s.web(), "PUT", &bobs, &[], b"abc").await?.status, 201, "other accounts aren't affected");
    // One of the four gives up, which makes room.
    drop(running.pop());
    assert_eq!(put_eventually(s.web(), &put, b"abc").await?, 201);
    Ok(())
}

#[tokio::test]
async fn the_sweep_leaves_running_uploads_alone() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let dir = s.srv.config().server.data_dir.join("uploads");
    let orphan = dir.join(".0123456789abcdef0123456789abcdef.part");
    std::fs::write(&orphan, b"left behind")?;
    let data = vec![3u8; 500];
    let (put, get) = slot(&mut alice, "run.bin", 500, None).await?;
    let mut tcp = start_put(s.web(), &put, 500, &data[..200]).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(quark::modules::upload::sweep(&s.srv, quark_testkit::quark_core::time::now_ms()).await, 1, "only the orphan goes");
    assert!(!orphan.exists());
    tcp.write_all(&data[200..]).await?;
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), tcp.read_to_end(&mut raw)).await??;
    assert!(raw.starts_with(b"HTTP/1.1 201"), "{}", String::from_utf8_lossy(&raw));
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.body, data);
    Ok(())
}

#[tokio::test]
async fn a_guessed_type_does_not_bind_the_upload() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    // The client named no type; the server guessed image/jpeg from the name, for serving only.
    let (put, get) = slot(&mut alice, "photo.jpg", 4, None).await?;
    let r = http_request(s.web(), "PUT", &put, &[("Content-Type", "application/octet-stream")], b"\xFF\xD8\xFF\xD9").await?;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.header("content-type"), Some("image/jpeg"));
    Ok(())
}

/// A JPEG whose EXIF carries a location.
fn jpeg_with_gps() -> Vec<u8> {
    let exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x88\x25\0\x04\0\0\0\x01\0\0\0\x1a\0\0\0\0GPS 52.52N 13.40E";
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0, (exif.len() + 2) as u8];
    jpeg.extend_from_slice(exif);
    jpeg.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0, 0x11, 0x22, 0xFF, 0xD9]);
    jpeg
}

#[tokio::test]
async fn photos_are_stored_exactly_as_sent_by_default() -> anyhow::Result<()> {
    // Clients check the file against the hash and size they shared with the link (XEP-0447).
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let jpeg = jpeg_with_gps();
    let (put, get) = slot(&mut alice, "IMG_0002.JPG", jpeg.len() as u64, Some("image/jpeg")).await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[("Content-Type", "image/jpeg")], &jpeg).await?.status, 201);
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.body, jpeg);
    Ok(())
}

#[tokio::test]
async fn jpeg_location_metadata_is_stripped() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options { extra_config: "[http]\nstrip_photo_metadata = true\n".into(), ..Default::default() }).await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let jpeg = jpeg_with_gps();
    let (put, get) = slot(&mut alice, "IMG_0001.JPG", jpeg.len() as u64, Some("image/jpeg")).await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[("Content-Type", "image/jpeg")], &jpeg).await?.status, 201);
    let r = http_request(s.web(), "GET", &get, &[], b"").await?;
    assert_eq!(r.body, [0xFF, 0xD8, 0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0, 0x11, 0x22, 0xFF, 0xD9]);
    assert_eq!(r.header("content-type"), Some("image/jpeg"));
    Ok(())
}

#[tokio::test]
async fn jpegs_under_another_name_or_type_are_stripped_too() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options { extra_config: "[http]\nstrip_photo_metadata = true\n".into(), ..Default::default() }).await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let jpeg = jpeg_with_gps();
    let (put, get) = slot(&mut alice, "photo.bin", jpeg.len() as u64, Some("application/octet-stream")).await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[("Content-Type", "application/octet-stream")], &jpeg).await?.status, 201);
    let r = http_request(s.web(), "GET", &get, &[], b"").await?;
    assert_eq!(r.body, [0xFF, 0xD8, 0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0, 0x11, 0x22, 0xFF, 0xD9]);
    // Anything else passes untouched, bytes that look a bit like a JPEG included.
    for body in [b"GPS 52.52N plain text".to_vec(), vec![0xFF, 0xD9, 1, 2, 3], vec![0xFF]] {
        let (put, get) = slot(&mut alice, "notes.txt", body.len() as u64, None).await?;
        assert_eq!(http_request(s.web(), "PUT", &put, &[], &body).await?.status, 201);
        assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.body, body);
    }
    Ok(())
}

#[tokio::test]
async fn uploads_off_removes_the_service() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    s.set_settings(|st| st.files.on = false).await?;
    let mut alice = s.login("alice", "password-a").await?;
    let items = alice.iq_get(Some(s.domain()), Element::new("query", ns::DISCO_ITEMS)).await?;
    assert!(!items.to_xml().contains(SERVICE));
    let r = alice.iq_get(Some(SERVICE), slot_request("a.txt", 1, None)).await?;
    assert_eq!(r.attr("type"), Some("error"));
    Ok(())
}

#[tokio::test]
async fn upload_preflight_allows_web_clients() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let r = http_request(s.web(), "OPTIONS", "/upload/0123456789abcdef0123456789abcdef/a.txt", &[("Origin", "https://app.example")], b"")
        .await?;
    assert_eq!(r.status, 204);
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    assert!(r.header("access-control-allow-methods").is_some_and(|m| m.contains("PUT")));
    Ok(())
}

/// Upload slots point where Quark's own HTTPS listener actually is. Without a proxy in front
/// that maps it to 443, that means naming its port, as the plain-HTTP redirect already does;
/// a URL on 443 with nothing there leaves every upload hanging until the client gives up.
#[tokio::test]
async fn slots_name_the_https_port_when_nothing_maps_it_to_443() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options { listen_extra: "https = [\"127.0.0.1:0\"]".into(), ..Default::default() }).await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let r = alice.iq_get(Some(SERVICE), slot_request("a.txt", 3, Some("text/plain"))).await?;
    let slot = r.get_child("slot", ns::HTTP_UPLOAD).expect("a slot");
    let put = slot.get_child("put", ns::HTTP_UPLOAD).and_then(|p| p.attr("url")).expect("a put url");
    let get = slot.get_child("get", ns::HTTP_UPLOAD).and_then(|p| p.attr("url")).expect("a get url");
    let base = format!("https://quark.test:{}/upload/", s.web_ports()[1].port());
    assert!(put.starts_with(&base), "{put} should start with {base}");
    assert!(get.starts_with(&base), "{get} should start with {base}");
    Ok(())
}

/// Behind a TCP proxy (Fly.io), the public port is 443 whatever the listener's own number.
#[tokio::test]
async fn slots_behind_a_tcp_proxy_stay_on_443() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options {
        listen_extra: "proxy_protocol = [\"192.0.2.0/24\"]\nhttps = [\"127.0.0.1:0\"]".into(),
        ..Default::default()
    })
    .await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let (put, _) = slot(&mut alice, "a.txt", 3, Some("text/plain")).await?;
    assert!(put.starts_with("/upload/"), "{put}");
    Ok(())
}

/// (put, get) URLs of a slot, as the client gets them.
async fn slot_urls(c: &mut Client, name: &str, size: u64, ctype: Option<&str>) -> anyhow::Result<(String, String)> {
    let r = c.iq_get(Some(SERVICE), slot_request(name, size, ctype)).await?;
    anyhow::ensure!(r.attr("type") == Some("result"), "slot refused: {r}");
    let slot = r.get_child("slot", ns::HTTP_UPLOAD).expect("a slot");
    let url = |n: &str| slot.get_child(n, ns::HTTP_UPLOAD).and_then(|p| p.attr("url")).map(String::from).expect("a url");
    Ok((url("put"), url("get")))
}

/// The path and query of an absolute URL.
fn path_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.find('/').map_or("/".into(), |i| rest[i..].to_string())
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8).collect()
}

/// `data` in HTTP/1.1 chunked encoding, cut into pieces of the given sizes in turn.
fn chunked(data: &[u8], sizes: &[usize]) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut at, mut k) = (0, 0);
    while at < data.len() {
        let n = sizes[k % sizes.len()].min(data.len() - at);
        out.extend_from_slice(format!("{n:x}\r\n").as_bytes());
        out.extend_from_slice(&data[at..at + n]);
        out.extend_from_slice(b"\r\n");
        at += n;
        k += 1;
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}

/// Reads until the server closes, then parses the final response (after any 1xx).
async fn read_response<S: AsyncRead + Unpin>(io: &mut S) -> anyhow::Result<HttpResponse> {
    let mut raw = Vec::new();
    match tokio::time::timeout(Duration::from_secs(60), io.read_to_end(&mut raw)).await? {
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof && !raw.is_empty() => {}
        r => {
            r?;
        }
    }
    let mut rest = &raw[..];
    while rest.starts_with(b"HTTP/1.1 1") {
        let end = rest.windows(4).position(|w| w == b"\r\n\r\n").expect("an interim response ends");
        rest = &rest[end + 4..];
    }
    parse_http_response(rest, false)
}

/// Reads one header block (an interim or final response's head) without waiting for the close.
async fn read_head<S: AsyncRead + Unpin>(io: &mut S) -> anyhow::Result<String> {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        anyhow::ensure!(tokio::time::timeout(Duration::from_secs(5), io.read(&mut b)).await?? == 1, "closed: {head:?}");
        head.push(b[0]);
    }
    Ok(String::from_utf8(head)?)
}

async fn send_raw<S: AsyncRead + AsyncWrite + Unpin>(mut io: S, head: &str, body: &[u8]) -> anyhow::Result<HttpResponse> {
    io.write_all(head.as_bytes()).await?;
    io.write_all(body).await?;
    io.flush().await?;
    read_response(&mut io).await
}

fn uploads_dir(s: &TestServer) -> std::path::PathBuf {
    s.srv.config().server.data_dir.join("uploads")
}

/// The root cause behind uploads failing behind Caddy and other HTTP/2 and HTTP/3 proxies: a
/// proxy that receives a body without a length forwards it chunked, and every such upload was
/// refused with 411. The size is now enforced as the body streams in instead.
#[tokio::test]
async fn a_body_forwarded_chunked_by_a_proxy_is_taken_and_its_size_enforced() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let head = |put: &str| {
        format!(
            "PUT {put} HTTP/1.1\r\nHost: quark.test\r\nX-Forwarded-For: 203.0.113.9\r\nX-Forwarded-Proto: https\r\n\
             Content-Type: video/mp4\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
        )
    };
    let data = pattern(300_000);
    let (put, get) = slot(&mut alice, "clip.mp4", data.len() as u64, Some("video/mp4")).await?;
    let r = send_raw(TcpStream::connect(s.web()).await?, &head(&put), &chunked(&data, &[1, 4095, 65_536, 7, 100_000])).await?;
    assert_eq!(r.status, 201, "{}", r.text());
    let r = http_request(s.web(), "GET", &get, &[], b"").await?;
    assert_eq!((r.status, r.header("content-length")), (200, Some("300000")));
    assert!(r.body == data, "the file is stored exactly as sent");

    // One byte too many is refused as it arrives, and the slot can be used again.
    let (put, get) = slot(&mut alice, "ten.mp4", 10, Some("video/mp4")).await?;
    let token = get.split('/').nth(2).unwrap().to_string();
    let r = send_raw(TcpStream::connect(s.web()).await?, &head(&put), &chunked(&pattern(11), &[6])).await?;
    assert_eq!(r.status, 413);
    let r = send_raw(TcpStream::connect(s.web()).await?, &head(&put), &chunked(&pattern(9), &[6])).await?;
    assert_eq!(r.status, 400, "one byte short");
    assert!(!uploads_dir(&s).join(format!(".{token}.part")).exists(), "no partial file is left behind");
    let r = send_raw(TcpStream::connect(s.web()).await?, &head(&put), &chunked(&pattern(10), &[3])).await?;
    assert_eq!(r.status, 201, "{}", r.text());

    // Neither a length nor chunks: nothing says how big the body is.
    let (put, _) = slot(&mut alice, "none.bin", 10, None).await?;
    let bare = format!("PUT {put} HTTP/1.1\r\nHost: quark.test\r\nConnection: close\r\n\r\n");
    assert_eq!(send_raw(TcpStream::connect(s.web()).await?, &bare, b"").await?.status, 411);
    Ok(())
}

/// A video of tens of MB over Quark's own HTTPS listener, the way phones send it: headers with
/// `Expect: 100-continue`, the body only after the go-ahead, and it lands on disk as it streams
/// (never held in memory). Then played back the way AVPlayer and browsers do, with ranges.
#[tokio::test]
async fn a_large_video_streams_to_disk_over_https_and_plays_back_in_ranges() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options { listen_extra: "https = [\"127.0.0.1:0\"]".into(), ..Default::default() }).await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let tls = s.web_ports()[1];
    let data = pattern(40 << 20);
    let (put, get) = slot_urls(&mut alice, "Holiday clip.mp4", data.len() as u64, Some("video/mp4")).await?;
    assert!(put.starts_with(&format!("https://quark.test:{}/upload/", tls.port())), "{put}");
    let (put, get) = (path_of(&put), path_of(&get));
    let token = get.split('/').nth(2).unwrap().to_string();
    let part = uploads_dir(&s).join(format!(".{token}.part"));

    let mut io = https_stream(tls, b"", "quark.test").await?;
    let head = format!(
        "PUT {put} HTTP/1.1\r\nHost: quark.test:{}\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n",
        tls.port(),
        data.len()
    );
    io.write_all(head.as_bytes()).await?;
    io.flush().await?;
    let interim = read_head(&mut io).await?;
    assert!(interim.starts_with("HTTP/1.1 100"), "the go-ahead comes before any body: {interim}");
    let half = data.len() / 2;
    for piece in data[..half].chunks(64 * 1024) {
        io.write_all(piece).await?;
    }
    io.flush().await?;
    let on_disk = || std::fs::metadata(&part).map_or(0, |m| m.len());
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while on_disk() + (1 << 20) < half as u64 && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(on_disk() + (1 << 20) >= half as u64, "half the body is on disk while the rest is still coming ({} bytes)", on_disk());
    for piece in data[half..].chunks(64 * 1024) {
        io.write_all(piece).await?;
    }
    io.flush().await?;
    let r = read_response(&mut io).await?;
    assert_eq!(r.status, 201, "{}", r.text());
    assert!(!part.exists());

    let fetch = |method: &'static str, headers: &'static [(&'static str, &'static str)]| {
        let get = get.clone();
        async move { https_request(tls, b"", "quark.test", method, &get, headers, b"").await }
    };
    let r = fetch("HEAD", &[]).await?;
    assert_eq!((r.status, r.header("content-length"), r.header("accept-ranges")), (200, Some("41943040"), Some("bytes")));
    assert_eq!(r.header("content-type"), Some("video/mp4"));
    assert!(r.header("content-disposition").is_some_and(|d| d.starts_with("inline")));
    // AVPlayer's first probe, then a seek into the middle, then the tail.
    let r = fetch("GET", &[("Range", "bytes=0-1")]).await?;
    assert_eq!((r.status, r.header("content-range")), (206, Some("bytes 0-1/41943040")));
    assert_eq!(r.body, &data[..2]);
    let r = fetch("GET", &[("Range", "bytes=20971520-21037055")]).await?;
    assert_eq!(r.status, 206);
    assert!(r.body == data[20_971_520..21_037_056]);
    let r = fetch("GET", &[("Range", "bytes=41943000-")]).await?;
    assert_eq!((r.header("content-range"), r.body.len()), (Some("bytes 41943000-41943039/41943040"), 40));
    let r = fetch("GET", &[]).await?;
    assert!(r.status == 200 && r.body == data, "the whole video comes back intact");
    Ok(())
}

/// A PUT a client announces with `Expect: 100-continue` is answered at once when it can't
/// succeed, so the phone doesn't send megabytes that would be thrown away.
#[tokio::test]
async fn refusals_come_before_the_body_is_sent() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let (put, _) = slot(&mut alice, "a.bin", 3, None).await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[], b"abc").await?.status, 201);
    let (big, _) = slot(&mut alice, "b.bin", 1000, None).await?;
    for (path, length, status) in [(&put, 3, "409"), (&big, 5_000_000, "413")] {
        let mut tcp = TcpStream::connect(s.web()).await?;
        let head = format!("PUT {path} HTTP/1.1\r\nHost: quark.test\r\nContent-Length: {length}\r\nExpect: 100-continue\r\n\r\n");
        tcp.write_all(head.as_bytes()).await?;
        let answer = read_head(&mut tcp).await?;
        assert!(answer.starts_with(&format!("HTTP/1.1 {status}")), "{answer}");
    }
    Ok(())
}

/// Two uploads to one slot at the same time (a client retrying while its first try still
/// runs): the second is refused, the first completes, and the file is the first one's.
#[tokio::test]
async fn a_second_upload_to_a_busy_slot_is_refused() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let first = vec![1u8; 2000];
    let (put, get) = slot(&mut alice, "a.bin", 2000, None).await?;
    let mut running = start_put(s.web(), &put, 2000, &first[..500]).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r = http_request(s.web(), "PUT", &put, &[], &[2u8; 2000]).await?;
    assert_eq!(r.status, 409, "{}", r.text());
    running.write_all(&first[500..]).await?;
    let r = read_response(&mut running).await?;
    assert_eq!(r.status, 201);
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.body, first);
    assert_eq!(http_request(s.web(), "PUT", &put, &[], &[2u8; 2000]).await?.status, 409, "and it stays used");
    Ok(())
}

/// Turning file sharing off stops uploads at once, slots already handed out included; files
/// already shared stay reachable, since they're linked in people's chat history.
#[tokio::test]
async fn turning_files_off_stops_uploads_to_slots_already_granted() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let (put, get) = slot(&mut alice, "kept.txt", 4, None).await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[], b"kept").await?.status, 201);
    let (pending, _) = slot(&mut alice, "late.txt", 4, None).await?;
    s.set_settings(|st| st.files.on = false).await?;
    assert_eq!(http_request(s.web(), "PUT", &pending, &[], b"late").await?.status, 403);
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.body, b"kept");
    Ok(())
}

/// Where slots point in each way of running Quark.
#[tokio::test]
async fn slot_urls_follow_public_url_and_the_web_listeners_own_tls() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options {
        listen_extra: "https = [\"127.0.0.1:0\"]".into(),
        extra_config: "[http]\npublic_url = \"https://files.example.net:8443/chat/\"\n".into(),
        ..Default::default()
    })
    .await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let (put, get) = slot_urls(&mut alice, "a.txt", 3, None).await?;
    assert!(put.starts_with("https://files.example.net:8443/chat/upload/") && put.contains("?e="), "public_url wins: {put}");
    assert!(get.starts_with("https://files.example.net:8443/chat/upload/") && !get.contains('?'), "{get}");

    // http.tls: the plain listener does TLS itself, so links name its port, and they work.
    let s = TestServer::start_with(Options { extra_config: "[http]\ntls = true\n".into(), ..Default::default() }).await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let web = s.web_ports()[0];
    let (put, get) = slot_urls(&mut alice, "b.txt", 3, Some("text/plain")).await?;
    assert!(put.starts_with(&format!("https://quark.test:{}/upload/", web.port())), "{put}");
    let r = https_request(web, b"", "quark.test", "PUT", &path_of(&put), &[], b"abc").await?;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(https_request(web, b"", "quark.test", "GET", &path_of(&get), &[], b"").await?.body, b"abc");
    Ok(())
}

/// The Fly.io path: Fly's proxy puts a PROXY header before the TLS handshake on 443, which
/// reaches Quark's own HTTPS listener; slots name 443, and the PUT and GET work through it.
#[tokio::test]
async fn uploads_work_through_a_tcp_proxy_with_proxy_protocol() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options {
        listen_extra: "proxy_protocol = [\"127.0.0.0/8\"]\nhttps = [\"127.0.0.1:0\"]".into(),
        ..Default::default()
    })
    .await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let tls = s.web_ports()[1];
    let hdr = quark::proxy::header("203.0.113.77:50123".parse()?, tls);
    let data = pattern(3 << 20);
    let (put, get) = slot_urls(&mut alice, "IMG_0001.HEIC", data.len() as u64, Some("image/heic")).await?;
    assert!(put.starts_with("https://quark.test/upload/"), "{put}");
    let r = https_request(tls, &hdr, "quark.test", "PUT", &path_of(&put), &[("Content-Type", "image/heic")], &data).await?;
    assert_eq!(r.status, 201, "{}", r.text());
    let r = https_request(tls, &hdr, "quark.test", "GET", &path_of(&get), &[], b"").await?;
    assert_eq!(r.header("content-type"), Some("image/heic"));
    assert!(r.body == data);
    Ok(())
}

/// Names with spaces, accents, other scripts and characters that mean something in URLs survive
/// the trip, whichever equivalent percent-encoding the app (or a proxy) puts on the path.
#[tokio::test]
async fn filenames_with_spaces_unicode_and_url_characters_round_trip() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    for (name, encoded) in [
        ("My photo (1).jpg", "My%20photo%20%281%29.jpg"),
        ("日本の夏 ü.png", "%E6%97%A5%E6%9C%AC%E3%81%AE%E5%A4%8F%20%C3%BC.png"),
        ("100% done #1.txt", "100%25%20done%20%231.txt"),
        ("a+b&c=d;e.pdf", "a%2Bb%26c%3Dd%3Be.pdf"),
    ] {
        let (put, get) = slot(&mut alice, name, 2, None).await?;
        assert!(get.ends_with(&format!("/{encoded}")), "{name}: {get}");
        // An app that writes the hex digits in lowercase and leaves parentheses unescaped.
        let respelled = put.replace(encoded, &lower_hex(encoded).replace("%28", "(").replace("%29", ")"));
        let r = http_request(s.web(), "PUT", &respelled, &[], b"ok").await?;
        assert_eq!(r.status, 201, "{name}: {respelled}: {}", r.text());
        let r = http_request(s.web(), "GET", &get, &[], b"").await?;
        assert_eq!(r.body, b"ok");
        let d = r.header("content-disposition").unwrap_or_default().to_string();
        assert!(d.contains(&format!("filename*=UTF-8''{encoded}")), "{name}: {d}");
        assert!(d.is_ascii(), "the header itself stays ASCII: {d}");
    }
    Ok(())
}

/// Percent-escapes with lowercase hex digits (`%C3%BC` as `%c3%bc`).
fn lower_hex(s: &str) -> String {
    let mut out = String::new();
    let mut left = 0;
    for c in s.chars() {
        if c == '%' {
            left = 2;
            out.push(c);
        } else if left > 0 {
            left -= 1;
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// A PNG with an eXIf chunk.
fn png_with_exif() -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in
        [(&b"IHDR"[..], &[0u8, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0][..]), (b"eXIf", b"MM\0\x2a\0\0\0\x08GPS"), (b"IEND", b"")]
    {
        v.extend_from_slice(&(data.len() as u32).to_be_bytes());
        v.extend_from_slice(kind);
        v.extend_from_slice(data);
        v.extend_from_slice(&[0, 0, 0, 0]);
    }
    v
}

/// The start of a HEIC file: an `ftyp` box, then a `meta` box naming an Exif item.
fn heic_with_exif() -> Vec<u8> {
    let mut v = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic".to_vec();
    v.extend_from_slice(b"\0\0\0\x1cmeta\0\0\0\0\0\0\0\x10iinf\0\0\0\0Exif");
    v.extend(pattern(5000));
    v
}

/// A JPEG of a few MB whose EXIF carries a location, with scan data long enough to cross many
/// network reads and stuffed 0xFF bytes in it, as encoders write them. Returns it with and
/// without the EXIF segment.
fn big_jpeg_with_gps() -> (Vec<u8>, Vec<u8>) {
    let exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x88\x25\0\x04\0\0\0\x01\0\0\0\x1a\0\0\0\0GPS 52.52N 13.40E";
    let mut scan: Vec<u8> = pattern(3 << 20).into_iter().map(|b| if b == 0xFF { 0xFE } else { b }).collect();
    for i in (1000..scan.len() - 1).step_by(4099) {
        scan[i] = 0xFF;
        scan[i + 1] = 0x00;
    }
    let sos = [0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0];
    let mut with = vec![0xFF, 0xD8, 0xFF, 0xE1, 0, (exif.len() + 2) as u8];
    with.extend_from_slice(exif);
    let mut without = vec![0xFF, 0xD8];
    for v in [&mut with, &mut without] {
        v.extend_from_slice(&sos);
        v.extend_from_slice(&scan);
        v.extend_from_slice(&[0xFF, 0xD9]);
    }
    (with, without)
}

/// With photo metadata stripping on, a multi-MB JPEG loses exactly its EXIF however the body
/// is cut up on the way, while PNG and HEIC photos (which the scrubber doesn't touch) and the
/// served types are left exactly as sent.
#[tokio::test]
async fn photo_stripping_handles_real_sized_jpegs_and_leaves_png_and_heic_intact() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options { extra_config: "[http]\nstrip_photo_metadata = true\n".into(), ..Default::default() }).await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let (jpeg, stripped) = big_jpeg_with_gps();
    let (put, get) = slot(&mut alice, "IMG_2001.JPG", jpeg.len() as u64, Some("image/jpeg")).await?;
    let head = format!("PUT {put} HTTP/1.1\r\nHost: quark.test\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
    let r = send_raw(TcpStream::connect(s.web()).await?, &head, &chunked(&jpeg, &[1, 3, 5, 4096, 1, 65_535])).await?;
    assert_eq!(r.status, 201, "{}", r.text());
    let r = http_request(s.web(), "GET", &get, &[], b"").await?;
    assert_eq!(r.header("content-length").map(String::from), Some(stripped.len().to_string()));
    assert!(r.body == stripped, "only the EXIF segment went");

    for (name, ctype, body) in [("IMG_2002.PNG", "image/png", png_with_exif()), ("IMG_2003.HEIC", "image/heic", heic_with_exif())] {
        let (put, get) = slot(&mut alice, name, body.len() as u64, Some(ctype)).await?;
        assert_eq!(http_request(s.web(), "PUT", &put, &[("Content-Type", ctype)], &body).await?.status, 201);
        let r = http_request(s.web(), "GET", &get, &[], b"").await?;
        assert_eq!(r.header("content-type"), Some(ctype));
        assert!(r.body == body, "{name} is stored byte for byte");
    }
    Ok(())
}

/// Web clients (Converse.js, Movim) upload from the browser: the preflight allows the headers
/// they ask for, and PUT, GET and HEAD answers can be read cross-origin.
#[tokio::test]
async fn browsers_can_upload_and_read_files_cross_origin() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let (put, get) = slot(&mut alice, "cat.png", 4, Some("image/png")).await?;
    let origin = ("Origin", "https://webchat.example");
    let asked = [origin, ("Access-Control-Request-Method", "PUT"), ("Access-Control-Request-Headers", "content-type,x-requested-with")];
    let r = http_request(s.web(), "OPTIONS", &put, &asked, b"").await?;
    assert_eq!(r.status, 204);
    assert_eq!(r.header("access-control-allow-origin"), Some("*"));
    assert_eq!(r.header("access-control-allow-headers"), Some("content-type,x-requested-with"));
    assert!(r.header("access-control-allow-methods").is_some_and(|m| m.contains("PUT") && m.contains("HEAD")));
    let r = http_request(s.web(), "PUT", &put, &[origin, ("Content-Type", "image/png")], b"\x89PNG").await?;
    assert_eq!((r.status, r.header("access-control-allow-origin")), (201, Some("*")));
    for method in ["GET", "HEAD"] {
        let r = http_request(s.web(), method, &get, &[origin, ("Range", "bytes=0-1")], b"").await?;
        assert_eq!((r.status, r.header("access-control-allow-origin")), (206, Some("*")), "{method}");
        assert!(r.header("access-control-expose-headers").is_some_and(|h| h.contains("Content-Range")));
    }
    Ok(())
}

/// Files are served from the chat domain, next to the dashboard: uploaded HTML and SVG must
/// never run script there, and only media and plain text show in the browser.
#[tokio::test]
async fn uploaded_html_and_svg_are_downloaded_and_cannot_run_script() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let page = b"<script>fetch('/dashboard/api/session')</script>";
    for (name, ctype, inline) in [
        ("page.html", Some("text/html"), false),
        ("logo.svg", Some("image/svg+xml"), false),
        ("page.xhtml", Some("application/xhtml+xml"), false),
        ("notes.txt", None, true),
        ("photo.jpg", None, true),
    ] {
        let (put, get) = slot(&mut alice, name, page.len() as u64, ctype).await?;
        assert_eq!(http_request(s.web(), "PUT", &put, &[], page).await?.status, 201);
        let r = http_request(s.web(), "GET", &get, &[], b"").await?;
        let disposition = r.header("content-disposition").unwrap_or_default();
        assert_eq!(disposition.starts_with("inline"), inline, "{name}: {disposition}");
        assert_eq!(r.header("x-content-type-options"), Some("nosniff"), "{name}");
        let csp = r.header("content-security-policy").unwrap_or_default();
        assert!(csp.contains("default-src 'none'") && csp.contains("sandbox") && !csp.contains("script-src"), "{name}: {csp}");
    }
    Ok(())
}

/// The uploads folder disappearing under a running server (a volume remounted, a cleanup script)
/// doesn't break uploads until a restart.
#[tokio::test]
async fn uploads_recreate_a_missing_uploads_folder() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    std::fs::remove_dir_all(uploads_dir(&s))?;
    let (put, get) = slot(&mut alice, "a.txt", 2, None).await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[], b"hi").await?.status, 201);
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.body, b"hi");
    Ok(())
}

/// A slot past its time is refused even with a URL whose own expiry hasn't come yet.
#[tokio::test]
async fn an_expired_slot_takes_no_upload() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password-a").await?;
    let mut alice = s.login("alice", "password-a").await?;
    let (put, get) = slot(&mut alice, "late.txt", 2, None).await?;
    let token = get.split('/').nth(2).unwrap().to_string();
    s.srv.db.write(move |t| t.execute("UPDATE uploads SET slot_expires = 1 WHERE token = ?1", [token])).await?;
    assert_eq!(http_request(s.web(), "PUT", &put, &[], b"hi").await?.status, 409);
    assert_eq!(http_request(s.web(), "GET", &get, &[], b"").await?.status, 404);
    Ok(())
}
