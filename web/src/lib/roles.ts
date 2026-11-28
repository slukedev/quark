import type { Role } from "./types";

export type Section = "overview" | "people" | "groups" | "settings" | "account";

export const SECTIONS: { id: Section; path: string; label: string; admin: boolean }[] = [
  { id: "overview", path: "/", label: "Overview", admin: true },
  { id: "people", path: "/people", label: "People", admin: true },
  { id: "groups", path: "/groups", label: "Groups", admin: true },
  { id: "settings", path: "/settings", label: "Settings", admin: true },
  { id: "account", path: "/account", label: "My account", admin: false },
];

export function sectionsFor(role: Role) {
  return SECTIONS.filter((s) => role === "admin" || !s.admin);
}

export function sectionOf(pathname: string): Section | null {
  const p = pathname.replace(/\/+$/, "") || "/";
  if (p === "/") return "overview";
  for (const s of SECTIONS) if (s.path !== "/" && (p === s.path || p.startsWith(`${s.path}/`))) return s.id;
  return null;
}

export function canSee(role: Role, pathname: string): boolean {
  const s = sectionOf(pathname);
  if (!s) return true;
  return role === "admin" || !SECTIONS.find((x) => x.id === s)!.admin;
}

export function homeFor(role: Role): string {
  return role === "admin" ? "/" : "/account";
}

/**
 * Where to go after signing in: back to the page the session ended on, if this role may see it. Only same-app paths
 * count, so a crafted ?next= can't send anyone off-site.
 */
export function afterSignIn(role: Role, next: string | null): string {
  if (!next || !next.startsWith("/") || next.startsWith("//") || next.includes("\\") || /^\/[a-z]+:/i.test(next)) return homeFor(role);
  if (next.startsWith("/sign-in")) return homeFor(role);
  const path = next.split(/[?#]/)[0]!;
  return canSee(role, path) ? next : homeFor(role);
}
