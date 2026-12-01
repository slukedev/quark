//! A server built in-process on a temporary directory, with fake client sessions whose queues
//! the bench reads directly, so no sockets, TLS or session actors are involved.

// Each bench binary uses a different part of this module.
#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;

use quark::accounts::Role;
use quark::c2s::session::SessionMsg;
use quark::config::Config;
use quark::server::{Host, Server};
use quark::sessions::{Queue, SessionHandle, SessionInfo};
use quark_core::{Element, Jid};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

pub const DOMAIN: &str = "a.test";

/// Like the server's own: multi-threaded, one worker per core.
pub fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a tokio runtime")
}

/// A server for [`DOMAIN`] with its database in `dir`, not listening.
pub fn server(dir: &Path) -> Arc<Server> {
    let (data, certs) = (dir.join("data"), dir.join("certs"));
    for d in [&data, &certs] {
        std::fs::create_dir_all(d).expect("creating a bench directory");
    }
    let text = format!("[server]\ndata_dir = {data:?}\n[tls]\ncert_dir = {certs:?}\n[[host]]\ndomain = \"{DOMAIN}\"\n");
    let path = dir.join("quark.toml");
    let cfg = Config::parse(&text, &path).expect("a valid bench config");
    quark::run::build(cfg).expect("a bench server")
}

pub fn host(srv: &Server) -> Arc<Host> {
    srv.host(DOMAIN).expect("the bench domain")
}

pub async fn create_accounts(srv: &Server, users: &[&str]) {
    for u in users {
        srv.accounts.create(DOMAIN, u, "correct-horse-battery", Role::Member).await.expect("creating a bench account");
    }
}

pub fn jid(s: &str) -> Jid {
    Jid::parse(s).expect("a valid JID")
}

/// A signed-in, available session whose stanzas land in `rx`.
pub struct Client {
    pub handle: Arc<SessionHandle>,
    rx: mpsc::UnboundedReceiver<SessionMsg>,
    queue: Arc<Queue>,
}

impl Client {
    pub fn connect(srv: &Server, full: &str, carbons: bool) -> Client {
        let (tx, rx) = mpsc::unbounded_channel();
        let queue = Queue::new(1 << 20, 1 << 30);
        let info = SessionInfo { ip: None, secure: true, since: 0, transport: "tcp", client: None, bind2: false, device: None };
        let handle = Arc::new(SessionHandle::new(jid(full), info, tx, queue.clone()));
        handle.presence.lock().available = true;
        handle.flags.lock().carbons = carbons;
        srv.sessions.add(handle.clone());
        Client { handle, rx, queue }
    }

    /// Takes everything queued for the client, as its session actor would.
    pub fn drain(&mut self) -> Vec<Element> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            if let SessionMsg::Deliver(el, size) = m {
                self.queue.release(size);
                out.push(el);
            }
        }
        out
    }

    pub fn drain_count(&mut self) -> usize {
        self.drain().len()
    }
}
