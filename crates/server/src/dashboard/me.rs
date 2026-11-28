//! `me.*`: what anyone signed in to the dashboard may do, always about their own account.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Instant;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{limit, store, Session};
use crate::admin::ApiError;
use crate::db::params;
use crate::modules::{invites, register};
use crate::server::Server;
use crate::settings::SignUp;

type R = Result<Value, ApiError>;

fn args<T: DeserializeOwned>(v: Value) -> Result<T, ApiError> {
    serde_json::from_value(v).map_err(|e| ApiError::invalid(format!("The request's arguments aren't right: {e}.")))
}

/// `ip`: the address the request came from, for the limits on wrong current passwords.
pub(super) async fn run(srv: &Arc<Server>, s: &Session, ip: IpAddr, cmd: &str, a: Value) -> R {
    let r = match cmd {
        "me.get" => get(srv, s).await,
        "me.password" => password(srv, s, ip, args(a)?).await,
        "me.signout" => sign_out(srv, s, args(a)?),
        "me.sessions" => sessions(srv, s).await,
        "me.sessions.revoke" => revoke(srv, s, args(a)?).await,
        "me.invite" => invite(srv, s).await,
        _ => return Err(ApiError::invalid(format!("There's no command called \"{}\".", cmd.chars().take(64).collect::<String>()))),
    };
    if cmd != "me.get" && cmd != "me.sessions" {
        crate::admin::audit("dashboard", Some(&s.jid), cmd, "", r.as_ref().err());
    }
    r
}

async fn get(srv: &Arc<Server>, s: &Session) -> R {
    let info = srv.accounts.info(&s.host.domain, &s.user).await?.ok_or_else(|| ApiError::not_found("This account no longer exists."))?;
    let bare = quark_core::Jid::bare_unchecked(&s.user, &s.host.domain);
    let mut list = srv.sessions.of(&bare);
    list.sort_by_key(|d| d.info.since);
    let devices: Vec<Value> = list
        .iter()
        .map(|d| {
            json!({
                "resource": d.jid.resource().unwrap_or_default(),
                "client": crate::admin::client_name(d),
                "ip": d.info.ip.map(|ip| ip.to_string()),
                "since": Some(d.info.since).filter(|&t| t > 0),
                "current": false,
            })
        })
        .collect();
    let (h, u) = (s.host.domain.clone(), s.user.clone());
    let bytes: i64 = srv
        .db
        .read(move |c| {
            c.query_row("SELECT COALESCE(SUM(size), 0) FROM uploads WHERE host = ?1 AND user = ?2 AND state = 2", params![h, u], |r| {
                r.get(0)
            })
        })
        .await?;
    let storage_mb = (bytes.max(0) as f64 / 1_048_576.0 * 10.0).round() / 10.0;
    Ok(json!({
        "jid": s.jid,
        "role": s.role,
        "created": Some(info.created).filter(|&t| t > 0),
        "passwordChanged": Some(info.password_changed).filter(|&t| t > 0),
        "lastActive": info.last_active,
        "devices": devices,
        "storageMb": storage_mb,
        "canInvite": s.host.settings().sign_up != SignUp::Closed,
        // Characters a new password needs (the `minPassword` setting); null: any but empty.
        "minPassword": s.host.settings().min_password.required(),
    }))
}

#[derive(Deserialize)]
struct Password {
    current: String,
    next: String,
}

/// Wrong current passwords count like wrong sign-ins: per address, and per account when the
/// `lockout` setting is on. A stolen session cookie can't guess the password any faster than a
/// sign-in page could.
async fn password(srv: &Arc<Server>, s: &Session, ip: IpAddr, a: Password) -> R {
    let limits = srv.ext::<limit::Limits>();
    let account = (s.host.domain.clone(), s.user.clone());
    let lockout = s.host.settings().lockout.clone();
    let now = Instant::now();
    if let Some(wait) = limits.wait(ip, &account, Some(&lockout), now) {
        return Err(ApiError::new("rate_limited", format!("Too many tries. Wait {} seconds, then try again.", wait.as_secs().max(1))));
    }
    register::check_new_password(&s.host, &a.next, crate::accounts::SetBy::Owner).map_err(|e| ApiError::invalid(e.to_string()))?;
    if a.current.len() > 1024 || srv.accounts.check_sign_in(&s.host.domain, &s.user, &a.current).await? != Some(true) {
        limits.fail(ip, account, Some(&lockout), now);
        return Err(ApiError::invalid("The current password isn't right."));
    }
    register::change_password_keeping(srv, &s.host, &s.user, &a.next, None, crate::accounts::SetBy::Owner, Some(&s.id)).await.map_err(
        |e| match e {
            crate::accounts::AccountError::Db(e) => ApiError::internal(e),
            e => ApiError::invalid(e.to_string()),
        },
    )?;
    Ok(json!({}))
}

#[derive(Deserialize)]
struct Resource {
    resource: String,
}

fn sign_out(srv: &Server, s: &Session, a: Resource) -> R {
    let bare = quark_core::Jid::bare_unchecked(&s.user, &s.host.domain);
    let device = bare.with_resource(&a.resource).ok().and_then(|full| srv.sessions.get(&full));
    let Some(d) = device else { return Err(ApiError::not_found("That device isn't signed in.")) };
    d.close("reset", Some("Signed out from the dashboard.".into()));
    Ok(json!({}))
}

async fn sessions(srv: &Server, s: &Session) -> R {
    let list = store::list(&srv.db, &s.host.domain, &s.user, &s.id, quark_core::time::now_ms()).await?;
    serde_json::to_value(list).map_err(ApiError::internal)
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

async fn revoke(srv: &Server, s: &Session, a: Id) -> R {
    if !store::revoke(&srv.db, &s.host.domain, &s.user, &a.id).await? {
        return Err(ApiError::not_found("That session has already ended."));
    }
    Ok(json!({}))
}

async fn invite(srv: &Arc<Server>, s: &Session) -> R {
    if s.host.settings().sign_up == SignUp::Closed {
        return Err(ApiError::forbidden(format!("Only admins can invite people to {} right now.", s.host.domain)));
    }
    let n = invites::NewInvite {
        host: &s.host.domain,
        username: None,
        inviter: Some(&s.user),
        role: crate::accounts::Role::Member,
        ttl_ms: invites::FRIEND_TTL_MS,
        reusable: false,
        reset: false,
    };
    match invites::create(srv, n).await {
        Ok(inv) => serde_json::to_value(inv).map_err(ApiError::internal),
        Err(invites::InviteError::Invalid(t)) => Err(ApiError::invalid(t)),
        Err(invites::InviteError::Db(e)) => Err(e.into()),
    }
}
