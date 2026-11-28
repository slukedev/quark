# Product

<!-- impeccable:product-schema 1 -->

Inferred from Luke's brief (no interview was possible in this session). Facts marked (inferred) need his confirmation.

## Platform

web

## Stack

Decided by Luke: a static SPA (Vite, React 19, TypeScript, Base UI, CSS modules with tokens) embedded in the Quark binary at `/dashboard/` and deployable unchanged to Vercel.

## Users

- **Admins** running their own Quark chat server for a family, a club or a small company. They sign in with their own chat account. They open the dashboard to check the server is fine, add people, send invites and change settings. (inferred: weekly, plus when something breaks)
- **Members** of that server. They sign in to see their devices, sign one out, change their password and, when allowed, invite a friend.

## Product Purpose

The visual way to run Quark: health at a glance, people and invites, group chats, every chat setting applied live, updates, and the config file for experts. Success: an admin can do every routine task without `quark ctl`, and nothing they do can surprise them.

## Positioning

Same login as the chat account, no separate admin password. Everything applies live. One binary serves the chat server and its dashboard.

## Operating Context

Phone and laptop, often on the go after a family member says "my messages are not arriving". Also hosted on Vercel against a server elsewhere.

## Capabilities and Constraints

- API: `/dashboard/api/*` (meta, session, call) over the admin command set in `docs/admin-api.md`.
- Roles: admin (everything), member (own account only, server-scoped).
- Data sizes: one to a few hosts, zero to thousands of accounts, a few rooms to hundreds.
- Must work from 320px up, in light and dark following the system, keyboard and screen reader.

## Brand Commitments

- Sibling of Gluon (`gluon/DESIGN.md`, `gluon/docs/COPY.md`): calm, plain words, state in one sentence, no pills, StateLine grammar, sodium only for "needs you". Its own identity on top.
- Name: Quark. "XMPP in a box".

## Evidence on Hand

No real usage data. The dev mock serves synthetic data only, and the UI must never show invented figures as real.

## Product Principles

1. State first: the first line says whether the server is fine.
2. Plain front, deep back: expert terms (stanzas, s2s, config) sit one step deeper.
3. Live and reversible: changes apply at once, undo on failure, and say so.
4. Safe by default: destructive actions need intent, sessions are short-lived.
