import { describe, expect, it } from "vitest";
import { afterSignIn, canSee, homeFor, sectionOf, sectionsFor } from "./roles";

describe("role gating", () => {
  it("shows members only their own account", () => {
    expect(sectionsFor("member").map((s) => s.id)).toEqual(["account"]);
    expect(sectionsFor("admin")).toHaveLength(5);
    for (const p of ["/", "/people", "/people/invites", "/groups", "/settings", "/settings/"]) expect(canSee("member", p)).toBe(false);
    expect(canSee("member", "/account")).toBe(true);
    expect(canSee("admin", "/people/invites")).toBe(true);
  });

  it("matches sections on path segments, not prefixes", () => {
    expect(sectionOf("/peoplex")).toBeNull();
    expect(sectionOf("/people/invites")).toBe("people");
    expect(sectionOf("/")).toBe("overview");
  });

  it("returns to the page the session ended on, only when it is safe and allowed", () => {
    expect(afterSignIn("admin", "/settings#groups")).toBe("/settings#groups");
    expect(afterSignIn("member", "/settings")).toBe(homeFor("member"));
    expect(afterSignIn("member", "/account?x=1")).toBe("/account?x=1");
    for (const evil of ["//evil.example", "https://evil.example", "/\\evil.example", "/javascript:alert(1)", "evil", "/sign-in?next=/"]) {
      expect(afterSignIn("admin", evil)).toBe("/");
    }
    expect(afterSignIn("admin", null)).toBe("/");
  });
});
